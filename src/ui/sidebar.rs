//! Linke Spalte: Konten und ihre Ordner.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::{gtk, prelude::*};
use gtk::pango;

use crate::models::{Account, Folder};

pub struct Sidebar {
    pub widget: gtk::ScrolledWindow,
    list: gtk::ListBox,
    folders: RefCell<Vec<Folder>>,
    accounts: Rc<RefCell<Vec<Account>>>,
    badges: RefCell<Vec<gtk::Label>>,
    updating: Cell<bool>,
}

impl Sidebar {
    pub fn new() -> Rc<Self> {
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::Browse)
            .css_classes(["navigation-sidebar"])
            .build();
        let widget = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&list)
            .build();
        Rc::new(Self {
            widget,
            list,
            folders: RefCell::default(),
            accounts: Rc::default(),
            badges: RefCell::default(),
            updating: Cell::new(false),
        })
    }

    pub fn connect_selected(self: &Rc<Self>, callback: impl Fn(Folder) + 'static) {
        let this = Rc::downgrade(self);
        // `row-activated` feuert auch beim erneuten Antippen des gewählten Ordners.
        let open = Rc::new(move |row: &gtk::ListBoxRow| {
            let Some(this) = this.upgrade() else { return };
            if this.updating.get() {
                return;
            }
            let folder = usize::try_from(row.index())
                .ok()
                .and_then(|index| this.folders.borrow().get(index).cloned());
            if let Some(folder) = folder {
                callback(folder);
            }
        });
        self.list.connect_row_activated(move |_, row| open(row));
    }

    /// Baut die Liste nur neu auf, wenn sich mehr als die Zähler geändert haben.
    pub fn update(&self, accounts: &[Account], folders: &[Folder], selected: Option<i64>) {
        let structure = |list: &[Folder]| -> Vec<Folder> {
            list.iter()
                .map(|f| Folder {
                    unread: 0,
                    ..f.clone()
                })
                .collect()
        };
        let rebuild = structure(&self.folders.borrow()) != structure(folders)
            || *self.accounts.borrow() != accounts;
        self.folders.replace(folders.to_vec());
        self.updating.set(true);
        if rebuild {
            self.accounts.replace(accounts.to_vec());
            self.rebuild(folders);
        }
        for (badge, folder) in self.badges.borrow().iter().zip(folders) {
            badge.set_visible(folder.unread > 0);
            badge.set_label(&folder.unread.to_string());
        }
        let index = folders.iter().position(|f| Some(f.id) == selected);
        let row = index.and_then(|index| self.list.row_at_index(index as i32));
        self.list.select_row(row.as_ref());
        self.updating.set(false);
    }

    fn rebuild(&self, folders: &[Folder]) {
        self.list.remove_all();
        let mut badges = Vec::new();
        for folder in folders {
            let badge = gtk::Label::builder()
                .css_classes(["caption", "count-badge"])
                .valign(gtk::Align::Center)
                .build();
            let content = gtk::Box::builder()
                .spacing(10)
                .margin_start(folder.depth().min(4) as i32 * 14)
                .build();
            content.append(&gtk::Image::from_icon_name(folder.icon_name()));
            content.append(
                &gtk::Label::builder()
                    .label(folder.display_name())
                    .xalign(0.0)
                    .hexpand(true)
                    .ellipsize(pango::EllipsizeMode::End)
                    .build(),
            );
            content.append(&badge);
            self.list
                .append(&gtk::ListBoxRow::builder().child(&content).build());
            badges.push(badge);
        }
        self.badges.replace(badges);

        let owners: Vec<i64> = folders.iter().map(|f| f.account_id).collect();
        let accounts = self.accounts.clone();
        self.list.set_header_func(move |row, _| {
            let index = row.index().max(0) as usize;
            let owner = owners.get(index);
            let first = index == 0 || owners.get(index - 1) != owner;
            let accounts = accounts.borrow();
            let account = accounts.iter().find(|a| Some(&a.id) == owner);
            match account {
                Some(account) if first => row.set_header(Some(
                    &gtk::Label::builder()
                        .label(&account.email)
                        .css_classes(["caption-heading", "dimmed"])
                        .xalign(0.0)
                        .ellipsize(pango::EllipsizeMode::Middle)
                        .margin_start(12)
                        .margin_top(if index == 0 { 6 } else { 18 })
                        .margin_bottom(6)
                        .build(),
                )),
                _ => row.set_header(gtk::Widget::NONE),
            }
        });
    }
}
