//! Mittlere Spalte: virtualisierte Liste der Konversationen.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use adw::{gtk, prelude::*};
use gtk::{gio, glib};

use super::thread_row::ThreadRow;
use crate::models::Thread;

/// So viele Konversationen kommen beim Scrollen ans Ende jeweils hinzu.
const PAGE: u32 = 200;

pub struct MessageList {
    pub widget: gtk::Stack,
    pub view: gtk::ListView,
    empty: adw::StatusPage,
    scroller: gtk::ScrolledWindow,
    store: gio::ListStore,
    selection: gtk::MultiSelection,
    threads: RefCell<Vec<Thread>>,
    limit: Cell<u32>,
    /// Programmatische Änderungen sollen keine Konversation öffnen.
    updating: Cell<bool>,
}

impl MessageList {
    pub fn new() -> Rc<Self> {
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let selection = gtk::MultiSelection::new(Some(store.clone()));

        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(|_, item| {
            if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
                item.set_child(Some(&ThreadRow::default()));
            }
        });
        factory.connect_bind(|_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            if let Some(object) = item.item().and_downcast::<glib::BoxedAnyObject>()
                && let Some(row) = item.child().and_downcast::<ThreadRow>()
            {
                row.bind(&object.borrow::<Thread>());
            }
        });

        let view = gtk::ListView::builder()
            .model(&selection)
            .factory(&factory)
            .css_classes(["navigation-sidebar"])
            .build();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&view)
            .build();
        let empty = adw::StatusPage::builder().css_classes(["compact"]).build();
        let widget = gtk::Stack::new();
        widget.add_named(&empty, Some("empty"));
        widget.add_named(&scroller, Some("list"));

        Rc::new(Self {
            widget,
            view,
            empty,
            scroller,
            store,
            selection,
            threads: RefCell::default(),
            limit: Cell::new(PAGE),
            updating: Cell::new(false),
        })
    }

    /// `callback` erhält nach jeder Änderung durch den Nutzer die ganze Auswahl.
    pub fn connect_selection(self: &Rc<Self>, callback: impl Fn(Vec<Thread>) + 'static) {
        let this = Rc::downgrade(self);
        self.selection.connect_selection_changed(move |_, _, _| {
            if let Some(this) = this.upgrade()
                && !this.updating.get()
            {
                callback(this.selected());
            }
        });
    }

    pub fn selected(&self) -> Vec<Thread> {
        let positions = self.selection.selection();
        self.threads
            .borrow()
            .iter()
            .enumerate()
            .filter(|(index, _)| positions.contains(*index as u32))
            .map(|(_, thread)| thread.clone())
            .collect()
    }

    /// Wählt eine einzelne Konversation aus und zeigt sie an.
    pub fn open(&self, thread_id: i64) {
        let position = self.threads.borrow().iter().position(|t| t.id == thread_id);
        if let Some(position) = position {
            self.selection.select_item(position as u32, true);
            self.view
                .scroll_to(position as u32, gtk::ListScrollFlags::FOCUS, None);
        }
    }

    /// `callback` lädt die Liste mit dem erhöhten [`Self::limit`] neu.
    pub fn connect_more(self: &Rc<Self>, callback: impl Fn() + 'static) {
        let this = Rc::downgrade(self);
        self.scroller.connect_edge_reached(move |_, position| {
            let Some(this) = this.upgrade() else { return };
            if position == gtk::PositionType::Bottom
                && this.threads.borrow().len() >= this.limit.get() as usize
            {
                this.limit.set(this.limit.get() + PAGE);
                callback();
            }
        });
    }

    pub fn limit(&self) -> u32 {
        self.limit.get()
    }

    /// Bereitet die Anzeige einer anderen Quelle vor.
    pub fn reset(&self) {
        self.limit.set(PAGE);
        self.clear_selection();
        self.scroller.vadjustment().set_value(0.0);
    }

    pub fn clear_selection(&self) {
        self.updating.set(true);
        self.selection.unselect_all();
        self.updating.set(false);
    }

    pub fn find(&self, thread_id: i64) -> Option<Thread> {
        self.threads
            .borrow()
            .iter()
            .find(|t| t.id == thread_id)
            .cloned()
    }

    /// Ersetzt nur den geänderten Abschnitt; Scrollposition und Auswahl bleiben.
    pub fn set_threads(&self, new: Vec<Thread>, placeholder: (&str, &str)) {
        self.empty.set_icon_name(Some(placeholder.0));
        self.empty.set_title(placeholder.1);
        self.widget
            .set_visible_child_name(if new.is_empty() { "empty" } else { "list" });

        let old = self.threads.take();
        let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
        let suffix = old[prefix..]
            .iter()
            .rev()
            .zip(new[prefix..].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let removed = old.len() - prefix - suffix;
        let added: Vec<_> = new[prefix..new.len() - suffix]
            .iter()
            .cloned()
            .map(glib::BoxedAnyObject::new)
            .collect();
        let chosen = self.selection.selection();
        let chosen: HashSet<i64> = old
            .iter()
            .enumerate()
            .filter(|(index, _)| chosen.contains(*index as u32))
            .map(|(_, thread)| thread.id)
            .collect();
        let positions = gtk::Bitset::new_empty();
        for (index, _) in new
            .iter()
            .enumerate()
            .filter(|(_, t)| chosen.contains(&t.id))
        {
            positions.add(index as u32);
        }
        let total = new.len() as u32;
        self.threads.replace(new);

        self.updating.set(true);
        if removed > 0 || !added.is_empty() {
            self.store.splice(prefix as u32, removed as u32, &added);
            self.selection
                .set_selection(&positions, &gtk::Bitset::new_range(0, total));
        }
        self.updating.set(false);
    }
}
