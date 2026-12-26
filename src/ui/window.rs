//! Hauptfenster: verbindet die drei Spalten mit der [`Engine`].

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::rc::Rc;
use std::time::Duration;

use adw::{gtk, prelude::*};
use gtk::{gdk, gio, glib};

use super::message_list::MessageList;
use super::reader::{AttachmentRef, Reader, ReaderAction, ReplyKind};
use super::sidebar::Sidebar;
use super::{account_dialog, add_action, composer, files, icon_button, preferences};
use crate::error::Result;
use crate::models::{
    Account, EmailDetail, Flag, Folder, FolderRole, OutgoingMessage, Settings, Thread, ThreadRef,
};
use crate::sync::{Engine, Event, ListSource, MoveTarget, NewMail};

/// Fasst schnell aufeinanderfolgende Änderungen beim Sync zusammen.
const REFRESH_DELAY: Duration = Duration::from_millis(150);
/// Wartezeit nach dem letzten Tastendruck in der Suche.
const SEARCH_DELAY_MS: u32 = 200;

pub struct MainWindow {
    app: adw::Application,
    engine: Engine,
    pub window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    stack: gtk::Stack,
    outer: adw::NavigationSplitView,
    inner: adw::NavigationSplitView,
    list_page: adw::NavigationPage,
    sidebar: Rc<Sidebar>,
    list: Rc<MessageList>,
    reader: Rc<Reader>,
    search_bar: gtk::SearchBar,
    search_entry: gtk::SearchEntry,
    banner: adw::Banner,
    sync_button: gtk::Button,
    sync_spinner: adw::Spinner,
    star_button: gtk::Button,
    read_button: gtk::Button,
    move_button: gtk::MenuButton,
    marked_bar: gtk::ActionBar,
    marked_label: gtk::Label,
    marked_move_button: gtk::MenuButton,
    /// Aktionen auf die offene oder die ausgewählten Konversationen
    thread_actions: RefCell<Vec<gio::SimpleAction>>,
    /// Antworten ergeben nur bei einer einzelnen Konversation Sinn.
    reply_actions: RefCell<Vec<gio::SimpleAction>>,

    accounts: RefCell<Vec<Account>>,
    folders: RefCell<Vec<Folder>>,
    folder: Cell<Option<i64>>,
    open: RefCell<Option<Thread>>,
    /// Mehrfachauswahl; dann ist `open` leer.
    marked: RefCell<Vec<Thread>>,
    /// Aus einer Benachrichtigung zu öffnen, sobald die Liste geladen ist
    wanted: Cell<Option<i64>>,
    settings: Cell<Settings>,
    notified: RefCell<HashSet<String>>,
    /// Teilweise geladene Nachrichten, die schon von selbst vervollständigt wurden
    completed: RefCell<HashSet<i64>>,
    syncing: RefCell<HashSet<i64>>,
    failures: RefCell<HashMap<i64, String>>,
    refresh_scheduled: Cell<bool>,
    /// Verwirft Ergebnisse, die von einer neueren Anfrage überholt wurden.
    list_request: Cell<u64>,
    reader_request: Cell<u64>,
}

impl MainWindow {
    pub fn new(
        app: &adw::Application,
        engine: Engine,
        events: async_channel::Receiver<Event>,
    ) -> Rc<Self> {
        let sidebar = Sidebar::new();
        let list = MessageList::new();
        let reader = Reader::new(&engine);

        // Linke Spalte
        let sync_button = icon_button("view-refresh-symbolic", "Aktualisieren (F5)", "win.sync");
        let sync_spinner = adw::Spinner::builder().visible(false).build();
        let menu = gio::Menu::new();
        menu.append(Some("Konto hinzufügen …"), Some("win.add-account"));
        menu.append(Some("Einstellungen"), Some("win.preferences"));
        menu.append(Some("Info zu Mailclient"), Some("win.about"));
        menu.append(Some("Beenden"), Some("app.quit"));
        let menu_button = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .tooltip_text("Hauptmenü")
            .menu_model(&menu)
            .primary(true)
            .build();
        let header = adw::HeaderBar::new();
        header.pack_start(&sync_button);
        header.pack_start(&sync_spinner);
        header.pack_end(&menu_button);
        let view = adw::ToolbarView::builder().content(&sidebar.widget).build();
        view.add_top_bar(&header);
        let sidebar_page = adw::NavigationPage::new(&view, "Mailclient");

        // Mittlere Spalte
        let search_entry = gtk::SearchEntry::builder()
            .placeholder_text("Alle Ordner durchsuchen")
            .search_delay(SEARCH_DELAY_MS)
            .hexpand(true)
            .build();
        let search_bar = gtk::SearchBar::builder().child(&search_entry).build();
        search_bar.connect_entry(&search_entry);
        let search_button = gtk::ToggleButton::builder()
            .icon_name("system-search-symbolic")
            .tooltip_text("Suchen (Strg+F)")
            .build();
        search_button
            .bind_property("active", &search_bar, "search-mode-enabled")
            .bidirectional()
            .build();
        let banner = adw::Banner::builder()
            .button_label("Erneut versuchen")
            .action_name("win.sync")
            .use_markup(false)
            .build();
        let header = adw::HeaderBar::new();
        header.pack_start(&icon_button(
            "mail-message-new-symbolic",
            "Neue Nachricht (Strg+N)",
            "win.compose",
        ));
        header.pack_end(&search_button);
        let marked_label = gtk::Label::builder().css_classes(["heading"]).build();
        let marked_move_button = gtk::MenuButton::builder()
            .icon_name("folder-symbolic")
            .tooltip_text("Auswahl verschieben")
            .direction(gtk::ArrowType::Up)
            .build();
        let marked_bar = gtk::ActionBar::builder().revealed(false).build();
        marked_bar.pack_start(&icon_button(
            "window-close-symbolic",
            "Auswahl aufheben (Esc)",
            "win.unmark",
        ));
        marked_bar.pack_start(&marked_label);
        marked_bar.pack_end(&icon_button(
            "user-trash-symbolic",
            "Auswahl löschen (Entf)",
            "win.delete",
        ));
        marked_bar.pack_end(&icon_button(
            "folder-download-symbolic",
            "Auswahl archivieren (Strg+K)",
            "win.archive",
        ));
        marked_bar.pack_end(&marked_move_button);
        marked_bar.pack_end(&icon_button(
            "mail-read-symbolic",
            "Auswahl gelesen/ungelesen (Strg+U)",
            "win.toggle-read",
        ));
        let view = adw::ToolbarView::builder().content(&list.widget).build();
        view.add_bottom_bar(&marked_bar);
        view.add_top_bar(&header);
        view.add_top_bar(&search_bar);
        view.add_top_bar(&banner);
        let list_page = adw::NavigationPage::new(&view, "Nachrichten");

        // Rechte Spalte
        let star_button = icon_button(
            "non-starred-symbolic",
            "Markieren (Strg+D)",
            "win.toggle-star",
        );
        let read_button = icon_button(
            "mail-unread-symbolic",
            "Als ungelesen markieren (Strg+U)",
            "win.toggle-read",
        );
        let move_button = gtk::MenuButton::builder()
            .icon_name("folder-symbolic")
            .tooltip_text("Verschieben")
            .sensitive(false)
            .build();
        let header = adw::HeaderBar::builder().show_title(false).build();
        header.pack_start(&icon_button(
            "mail-reply-sender-symbolic",
            "Antworten (Strg+R)",
            "win.reply",
        ));
        let reply_all_button = icon_button(
            "mail-reply-all-symbolic",
            "Allen antworten (Strg+Umschalt+R)",
            "win.reply-all",
        );
        let forward_button = icon_button(
            "mail-forward-symbolic",
            "Weiterleiten (Strg+L)",
            "win.forward",
        );
        header.pack_start(&reply_all_button);
        header.pack_start(&forward_button);
        let reader_header = header.clone();
        header.pack_end(&icon_button(
            "user-trash-symbolic",
            "Löschen (Entf)",
            "win.delete",
        ));
        header.pack_end(&icon_button(
            "folder-download-symbolic",
            "Archivieren (Strg+K)",
            "win.archive",
        ));
        header.pack_end(&move_button);
        header.pack_end(&read_button);
        header.pack_end(&star_button);
        let view = adw::ToolbarView::builder().content(&reader.widget).build();
        view.add_top_bar(&header);
        let reader_page = adw::NavigationPage::new(&view, "Konversation");

        let inner = adw::NavigationSplitView::builder()
            .sidebar(&list_page)
            .content(&reader_page)
            .min_sidebar_width(290.0)
            .max_sidebar_width(420.0)
            .sidebar_width_fraction(0.36)
            .build();
        let outer = adw::NavigationSplitView::builder()
            .sidebar(&sidebar_page)
            .content(&adw::NavigationPage::new(&inner, "Nachrichten"))
            .min_sidebar_width(200.0)
            .max_sidebar_width(260.0)
            .sidebar_width_fraction(0.2)
            .show_content(true)
            .build();

        let welcome = adw::StatusPage::builder()
            .icon_name("mail-unread-symbolic")
            .title("Willkommen")
            .description("Richte ein E-Mail-Konto ein, um loszulegen.")
            .child(
                &gtk::Button::builder()
                    .label("Konto hinzufügen")
                    .action_name("win.add-account")
                    .halign(gtk::Align::Center)
                    .css_classes(["pill", "suggested-action"])
                    .build(),
            )
            .build();
        let welcome_view = adw::ToolbarView::builder().content(&welcome).build();
        welcome_view.add_top_bar(&adw::HeaderBar::builder().show_title(false).build());

        let stack = gtk::Stack::new();
        stack.add_named(&outer, Some("mail"));
        stack.add_named(&welcome_view, Some("welcome"));
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&stack));
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("Mailclient")
            .default_width(1200)
            .default_height(760)
            .width_request(360)
            .height_request(300)
            .content(&toasts)
            .build();

        // Adaptiv: erst rutschen die Ordner, dann auch die Liste hinter einen Zurück-Knopf.
        for (condition, views) in [
            ("max-width: 940sp", &[&outer][..]),
            ("max-width: 640sp", &[&outer, &inner][..]),
        ] {
            if let Ok(condition) = adw::BreakpointCondition::parse(condition) {
                let breakpoint = adw::Breakpoint::new(condition);
                for view in views {
                    breakpoint.add_setter(*view, "collapsed", Some(&true.to_value()));
                }
                if views.len() > 1 {
                    // Platz sparen; beides steht auch unter jeder Nachricht.
                    for button in [&reply_all_button, &forward_button] {
                        breakpoint.add_setter(button, "visible", Some(&false.to_value()));
                    }
                }
                window.add_breakpoint(breakpoint);
            }
        }

        // Neben der sichtbaren Liste wäre der Zurück-Knopf der äußeren Ansicht doppelt.
        inner
            .bind_property("collapsed", &reader_header, "show-back-button")
            .sync_create()
            .build();

        let this = Rc::new(Self {
            app: app.clone(),
            engine,
            window,
            toasts,
            stack,
            outer,
            inner,
            list_page,
            sidebar,
            list,
            reader,
            search_bar,
            search_entry,
            banner,
            sync_button,
            sync_spinner,
            star_button,
            read_button,
            move_button,
            marked_bar,
            marked_label,
            marked_move_button,
            thread_actions: RefCell::default(),
            reply_actions: RefCell::default(),
            accounts: RefCell::default(),
            folders: RefCell::default(),
            folder: Cell::default(),
            open: RefCell::default(),
            marked: RefCell::default(),
            wanted: Cell::default(),
            settings: Cell::default(),
            notified: RefCell::default(),
            completed: RefCell::default(),
            syncing: RefCell::default(),
            failures: RefCell::default(),
            refresh_scheduled: Cell::default(),
            list_request: Cell::default(),
            reader_request: Cell::default(),
        });
        this.connect_actions();
        this.connect_widgets();
        this.listen(events);
        this.start();
        this
    }

    pub fn present(&self) {
        self.window.present();
    }

    fn action(self: &Rc<Self>, name: &str, f: impl Fn(&Rc<Self>) + 'static) -> gio::SimpleAction {
        let this = Rc::downgrade(self);
        add_action(&self.window, name, move || {
            if let Some(this) = this.upgrade() {
                f(&this);
            }
        })
    }

    fn connect_actions(self: &Rc<Self>) {
        self.action("sync", |this| this.engine.sync_all());
        self.action("add-account", |this| this.add_account());
        self.action("preferences", |this| this.show_preferences());
        self.action("about", |this| {
            adw::AboutDialog::builder()
                .application_name("Mailclient")
                .application_icon(crate::APP_ID)
                .version(env!("CARGO_PKG_VERSION"))
                .comments("Schlanker E-Mail-Client für GNOME")
                .build()
                .present(Some(&this.window));
        });
        self.action("search", |this| {
            this.search_bar.set_search_mode(true);
            this.search_entry.grab_focus();
        });
        self.action("compose", |this| {
            this.compose(OutgoingMessage::default(), None);
        });
        self.action("unmark", |this| {
            if !this.marked.borrow().is_empty() {
                this.close_thread();
            }
        });

        self.reply_actions.replace(vec![
            self.action("reply", |this| this.reply_latest(ReplyKind::Reply)),
            self.action("reply-all", |this| this.reply_latest(ReplyKind::ReplyAll)),
            self.action("forward", |this| this.reply_latest(ReplyKind::Forward)),
        ]);
        let actions = vec![
            self.action("archive", |this| this.move_chosen(MoveTarget::Archive)),
            self.action("delete", |this| this.delete_chosen()),
            self.action("toggle-star", |this| {
                this.toggle(Flag::Flagged, |chosen| chosen.iter().any(|t| !t.flagged));
            }),
            self.action("toggle-read", |this| {
                this.toggle(Flag::Seen, |chosen| chosen.iter().any(|t| t.unread > 0));
            }),
        ];
        self.thread_actions.replace(actions);
        self.set_open(None);
    }

    fn connect_widgets(self: &Rc<Self>) {
        self.sidebar.connect_selected(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |folder| this.select_folder(&folder)
        ));
        self.list.connect_selection(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |threads| this.selection_changed(threads)
        ));
        self.list.connect_more(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move || this.load_list()
        ));

        // Entf nur in der Liste, damit es in Textfeldern Zeichen löscht.
        let shortcuts = gtk::ShortcutController::new();
        shortcuts.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("Delete"),
            Some(gtk::NamedAction::new("win.delete")),
        ));
        shortcuts.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("Escape"),
            Some(gtk::NamedAction::new("win.unmark")),
        ));
        self.list.view.add_controller(shortcuts);

        self.search_entry.connect_search_changed(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                this.close_thread();
                this.list.reset();
                this.update_title();
                this.load_list();
            }
        ));
        // Beim Zurückgehen in der schmalen Ansicht muss dieselbe Zeile erneut wählbar sein.
        self.inner.connect_show_content_notify(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |inner| {
                if inner.is_collapsed() && !inner.shows_content() {
                    this.close_thread();
                }
            }
        ));

        self.reader.connect_action(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |action| this.handle_reader(action)
        ));

        for button in [&self.move_button, &self.marked_move_button] {
            button.set_create_popup_func(glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |button| button.set_popover(Some(&this.move_popover()))
            ));
        }

        // Wer das Fenster ansieht, braucht die Benachrichtigungen nicht mehr.
        self.window.connect_is_active_notify(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |window| {
                if window.is_active() {
                    for id in this.notified.take() {
                        this.app.withdraw_notification(&id);
                    }
                }
            }
        ));
        self.window.connect_close_request(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |window| {
                if !this.settings.get().background {
                    return glib::Propagation::Proceed;
                }
                // Gibt auch die Prozesse der Webansichten frei.
                this.close_thread();
                window.set_visible(false);
                glib::Propagation::Stop
            }
        ));

        let network = gio::NetworkMonitor::default();
        network.connect_network_changed(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_, available| {
                if available && !this.failures.borrow().is_empty() {
                    this.engine.sync_all();
                }
            }
        ));
    }

    fn listen(self: &Rc<Self>, events: async_channel::Receiver<Event>) {
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Ok(event) = events.recv().await {
                let Some(this) = this.upgrade() else { return };
                match event {
                    Event::SyncStarted { account_id } => {
                        this.syncing.borrow_mut().insert(account_id);
                        this.update_status();
                    }
                    Event::SyncFinished { account_id } => {
                        this.syncing.borrow_mut().remove(&account_id);
                        this.failures.borrow_mut().remove(&account_id);
                        this.update_status();
                    }
                    Event::SyncFailed {
                        account_id,
                        message,
                    } => {
                        this.syncing.borrow_mut().remove(&account_id);
                        this.failures.borrow_mut().insert(account_id, message);
                        this.update_status();
                    }
                    Event::Changed => this.schedule_refresh(),
                    Event::NewMail(mails) => this.notify(&mails),
                    Event::Notice(message) => this.toast(&message),
                }
            }
        });
    }

    fn start(self: &Rc<Self>) {
        let this = self.clone();
        let settings = self.engine.run(Engine::settings);
        let task = self.engine.run(Engine::start);
        glib::spawn_future_local(async move {
            if let Some(settings) = this.report(settings.await) {
                this.settings.set(settings);
            }
            if let Some(accounts) = this.report(task.await) {
                let first_start = accounts.is_empty();
                this.apply_accounts(accounts);
                this.refresh().await;
                if first_start {
                    this.add_account();
                }
            }
        });
    }

    // --- Zustand ---

    fn toast(&self, message: &str) {
        self.toasts
            .add_toast(adw::Toast::new(&glib::markup_escape_text(message)));
    }

    fn report<T>(&self, result: Result<T>) -> Option<T> {
        result
            .inspect_err(|error| {
                tracing::error!(%error);
                self.toast(&error.to_string());
            })
            .ok()
    }

    /// Startet eine Aktion und meldet nur Fehler; Erfolg zeigt `Event::Changed`.
    fn perform(self: &Rc<Self>, task: impl Future<Output = Result<()>> + 'static) {
        let this = self.clone();
        glib::spawn_future_local(async move {
            this.report(task.await);
        });
    }

    fn update_status(&self) {
        // Ereignisse eines gerade entfernten Kontos nicht mehr anzeigen.
        let known: HashSet<i64> = self.accounts.borrow().iter().map(|a| a.id).collect();
        self.failures
            .borrow_mut()
            .retain(|id, _| known.contains(id));
        let syncing = !self.syncing.borrow().is_disjoint(&known);
        self.sync_button.set_visible(!syncing);
        self.sync_spinner.set_visible(syncing);

        let failures = self.failures.borrow();
        let accounts = self.accounts.borrow();
        let text: Vec<String> = accounts
            .iter()
            .filter_map(|a| failures.get(&a.id).map(|error| (a, error)))
            .map(|(account, error)| {
                if accounts.len() > 1 {
                    format!("{}: {error}", account.email)
                } else {
                    error.clone()
                }
            })
            .collect();
        self.banner.set_revealed(!text.is_empty());
        if !text.is_empty() {
            self.banner.set_title(&text.join("\n"));
        }
    }

    fn apply_accounts(&self, accounts: Vec<Account>) {
        self.stack.set_visible_child_name(if accounts.is_empty() {
            "welcome"
        } else {
            "mail"
        });
        self.accounts.replace(accounts);
        self.update_status();
    }

    fn reload_accounts(self: &Rc<Self>) {
        let this = self.clone();
        let task = self
            .engine
            .run(|engine| async move { engine.accounts().await });
        glib::spawn_future_local(async move {
            if let Some(accounts) = this.report(task.await) {
                this.apply_accounts(accounts);
                this.refresh().await;
            }
        });
    }

    fn schedule_refresh(self: &Rc<Self>) {
        if self.refresh_scheduled.replace(true) {
            return;
        }
        let this = self.clone();
        glib::spawn_future_local(async move {
            glib::timeout_future(REFRESH_DELAY).await;
            this.refresh_scheduled.set(false);
            this.refresh().await;
        });
    }

    /// Liest Ordner, Liste und offene Konversation neu aus der Datenbank.
    async fn refresh(self: &Rc<Self>) {
        let task = self.engine.run(Engine::folders);
        let Some(folders) = self.report(task.await) else {
            return;
        };
        let current = self.folder.get();
        if !folders.iter().any(|f| Some(f.id) == current) {
            self.folder.set(folders.first().map(|f| f.id));
            self.close_thread();
        }
        self.folders.replace(folders);
        self.sidebar.update(
            &self.accounts.borrow(),
            &self.folders.borrow(),
            self.folder.get(),
        );
        self.update_title();
        self.load_list();
        self.load_reader(true);
    }

    fn current_folder(&self) -> Option<Folder> {
        self.folder_by_id(self.folder.get()?)
    }

    fn folder_by_id(&self, id: i64) -> Option<Folder> {
        self.folders.borrow().iter().find(|f| f.id == id).cloned()
    }

    fn update_title(&self) {
        let title = if self.search_entry.text().trim().is_empty() {
            self.current_folder()
                .map_or_else(|| "Nachrichten".into(), |f| f.display_name().to_owned())
        } else {
            "Suchergebnisse".to_owned()
        };
        self.list_page.set_title(&title);
    }

    fn select_folder(self: &Rc<Self>, folder: &Folder) {
        let changed = self.folder.replace(Some(folder.id)) != Some(folder.id);
        let searching = !self.search_entry.text().is_empty();
        self.outer.set_show_content(true);
        if changed || searching {
            self.inner.set_show_content(false);
            self.close_thread();
            self.search_entry.set_text("");
            self.search_bar.set_search_mode(false);
            self.list.reset();
            self.update_title();
            self.load_list();
        }
    }

    fn load_list(self: &Rc<Self>) {
        let Some(folder) = self.current_folder() else {
            let syncing = !self.syncing.borrow().is_empty();
            let title = if syncing {
                "Ordner werden geladen …"
            } else {
                "Keine Ordner"
            };
            self.list
                .set_threads(Vec::new(), ("folder-symbolic", title));
            return;
        };
        let query = self.search_entry.text().trim().to_owned();
        let (source, placeholder) = if query.is_empty() {
            (
                ListSource::Folder(folder.id),
                ("mail-read-symbolic", "Keine Nachrichten"),
            )
        } else {
            (
                ListSource::Search {
                    account_id: folder.account_id,
                    folder_id: folder.id,
                    query,
                },
                ("edit-find-symbolic", "Keine Treffer"),
            )
        };
        let request = self.list_request.get() + 1;
        self.list_request.set(request);
        let limit = self.list.limit();
        let task = self.engine.run(move |engine| engine.threads(source, limit));
        let this = self.clone();
        glib::spawn_future_local(async move {
            let result = task.await;
            if this.list_request.get() != request {
                return;
            }
            let Some(threads) = this.report(result) else {
                return;
            };
            this.list.set_threads(threads, placeholder);
            let open = this.open.borrow().as_ref().map(|t| t.id);
            if let Some(thread) = open.and_then(|id| this.list.find(id)) {
                this.set_open(Some(thread));
            }
            if !this.marked.borrow().is_empty() {
                // Verschwundene Konversationen gehören nicht mehr zur Auswahl.
                this.set_marked(this.list.selected());
            }
            if let Some(id) = this.wanted.take() {
                this.list.open(id);
            }
        });
    }

    // --- Leseansicht ---

    /// Worauf sich Aktionen beziehen: die Mehrfachauswahl, sonst das Offene.
    fn chosen(&self) -> Vec<Thread> {
        let marked = self.marked.borrow();
        if marked.is_empty() {
            self.open.borrow().iter().cloned().collect()
        } else {
            marked.clone()
        }
    }

    fn set_open(&self, thread: Option<Thread>) {
        self.open.replace(thread);
        self.update_actions();
    }

    fn update_actions(&self) {
        let chosen = self.chosen();
        for action in self.thread_actions.borrow().iter() {
            action.set_enabled(!chosen.is_empty());
        }
        for action in self.reply_actions.borrow().iter() {
            action.set_enabled(self.open.borrow().is_some());
        }
        self.move_button.set_sensitive(!chosen.is_empty());
        let flagged = !chosen.is_empty() && chosen.iter().all(|t| t.flagged);
        let unread = chosen.iter().any(|t| t.unread > 0);
        self.star_button.set_icon_name(if flagged {
            "starred-symbolic"
        } else {
            "non-starred-symbolic"
        });
        self.star_button.set_tooltip_text(Some(if flagged {
            "Markierung entfernen (Strg+D)"
        } else {
            "Markieren (Strg+D)"
        }));
        self.read_button.set_icon_name(if unread {
            "mail-read-symbolic"
        } else {
            "mail-unread-symbolic"
        });
        self.read_button.set_tooltip_text(Some(if unread {
            "Als gelesen markieren (Strg+U)"
        } else {
            "Als ungelesen markieren (Strg+U)"
        }));
        let marked = self.marked.borrow().len();
        self.marked_bar.set_revealed(marked > 0);
        if marked > 0 {
            self.marked_label.set_label(&format!("{marked} ausgewählt"));
        }
    }

    fn selection_changed(self: &Rc<Self>, mut threads: Vec<Thread>) {
        // Schmale Ansicht: ein einfacher Klick blättert sofort weiter. Mit Strg
        // oder Umschalt beginnt deshalb schon die erste Zeile eine Auswahl.
        let extending = self.inner.is_collapsed()
            && gtk::prelude::WidgetExt::display(&self.window)
                .default_seat()
                .and_then(|seat| seat.keyboard())
                .is_some_and(|keyboard| {
                    keyboard
                        .modifier_state()
                        .intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK)
                });
        if threads.len() > 1 || (extending && !threads.is_empty()) {
            self.set_marked(threads);
            return;
        }
        self.marked.take();
        match threads.pop() {
            Some(thread) => self.open_thread(thread),
            None => self.close_thread(),
        }
    }

    fn set_marked(&self, threads: Vec<Thread>) {
        if threads.is_empty() {
            self.close_thread();
            return;
        }
        // Verwirft ein noch laufendes Laden der zuvor offenen Konversation.
        self.reader_request.set(self.reader_request.get() + 1);
        self.reader.show_marked(threads.len());
        self.marked.replace(threads);
        self.set_open(None);
    }

    fn open_thread(self: &Rc<Self>, thread: Thread) {
        self.set_open(Some(thread));
        self.inner.set_show_content(true);
        self.load_reader(false);
    }

    fn close_thread(&self) {
        self.reader_request.set(self.reader_request.get() + 1);
        self.list.clear_selection();
        self.reader.clear();
        self.marked.take();
        self.set_open(None);
    }

    fn load_reader(self: &Rc<Self>, refresh: bool) {
        let Some(thread) = self.open.borrow().clone() else {
            return;
        };
        // Ein laufendes erstes Laden nicht durch eine Aktualisierung verdrängen.
        let request = if refresh {
            self.reader_request.get()
        } else {
            self.reader_request.get() + 1
        };
        self.reader_request.set(request);
        let (id, folder_id) = (thread.id, thread.folder_id);
        let reference = ThreadRef {
            everywhere: false,
            ..thread.reference()
        };
        let task = self
            .engine
            .run(move |engine| engine.thread_details(id, folder_id));
        let this = self.clone();
        glib::spawn_future_local(async move {
            let result = task.await;
            if this.reader_request.get() != request {
                return;
            }
            let Some(details) = this.report(result) else {
                return;
            };
            if details.is_empty() {
                this.inner.set_show_content(false);
                this.close_thread();
                return;
            }
            this.reader.show(details, refresh);
            // Erst als gelesen markieren, wenn die Nachricht wirklich zu sehen ist.
            if !refresh && thread.unread > 0 {
                this.perform(
                    this.engine
                        .run(move |e| e.set_flag(vec![reference], Flag::Seen, true)),
                );
            }
        });
    }

    // --- Aktionen ---

    fn toggle(self: &Rc<Self>, flag: Flag, value: impl Fn(&[Thread]) -> bool) {
        let chosen = self.chosen();
        let value = value(&chosen);
        let threads = references(&chosen);
        self.perform(self.engine.run(move |e| e.set_flag(threads, flag, value)));
    }

    /// Schließt die betroffenen Konversationen, sobald die Aktion gelingt.
    fn finish_chosen(
        self: &Rc<Self>,
        chosen: &[Thread],
        task: impl Future<Output = Result<()>> + 'static,
    ) {
        let ids: Vec<i64> = chosen.iter().map(|t| t.id).collect();
        let this = self.clone();
        glib::spawn_future_local(async move {
            let done = this.report(task.await).is_some();
            let unchanged = this.chosen().iter().map(|t| t.id).eq(ids);
            if done && unchanged {
                this.inner.set_show_content(false);
                this.close_thread();
            }
        });
    }

    fn move_chosen(self: &Rc<Self>, target: MoveTarget) {
        let chosen = self.chosen();
        let archived = |thread: &Thread| {
            self.folder_by_id(thread.folder_id)
                .is_some_and(|f| f.role == FolderRole::Archive)
        };
        if target == MoveTarget::Archive && chosen.iter().all(archived) {
            self.toast(if chosen.len() == 1 {
                "Die Konversation ist bereits archiviert"
            } else {
                "Die Auswahl ist bereits archiviert"
            });
            return;
        }
        let threads = references(&chosen);
        let task = self.engine.run(move |e| e.move_threads(threads, target));
        self.finish_chosen(&chosen, task);
    }

    fn delete_chosen(self: &Rc<Self>) {
        let chosen = self.chosen();
        let in_trash = |thread: &Thread| {
            self.folder_by_id(thread.folder_id)
                .is_some_and(|f| f.role == FolderRole::Trash)
        };
        if chosen.is_empty() {
            return;
        }
        if !chosen.iter().all(in_trash) {
            self.move_chosen(MoveTarget::Trash);
            return;
        }

        let what = if chosen.len() == 1 {
            "Die Konversation wird".to_owned()
        } else {
            format!("{} Konversationen werden", chosen.len())
        };
        let dialog = adw::AlertDialog::new(
            Some("Endgültig löschen?"),
            Some(&format!(
                "{what} auch auf dem Server gelöscht. Das lässt sich nicht rückgängig machen."
            )),
        );
        dialog.add_responses(&[("cancel", "Abbrechen"), ("delete", "Löschen")]);
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        dialog.set_close_response("cancel");
        dialog.connect_response(
            Some("delete"),
            glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |_, _| {
                    let threads = references(&chosen);
                    let task = this.engine.run(move |e| e.delete_permanently(threads));
                    this.finish_chosen(&chosen, task);
                }
            ),
        );
        dialog.present(Some(&self.window));
    }

    fn move_popover(self: &Rc<Self>) -> gtk::Popover {
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["navigation-sidebar"])
            .build();
        let popover = gtk::Popover::builder()
            .child(
                &gtk::ScrolledWindow::builder()
                    .hscrollbar_policy(gtk::PolicyType::Never)
                    .propagate_natural_height(true)
                    .propagate_natural_width(true)
                    .max_content_height(400)
                    .child(&list)
                    .build(),
            )
            .build();
        let source = self
            .chosen()
            .first()
            .and_then(|t| self.folder_by_id(t.folder_id));
        let Some(source) = source else {
            return popover;
        };
        let targets: Vec<Folder> = self
            .folders
            .borrow()
            .iter()
            .filter(|f| f.account_id == source.account_id && f.id != source.id)
            .cloned()
            .collect();
        for folder in &targets {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            row.append(&gtk::Image::from_icon_name(folder.icon_name()));
            row.append(&gtk::Label::new(Some(folder.display_name())));
            list.append(&row);
        }
        list.connect_row_activated(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            popover,
            move |_, row| {
                popover.popdown();
                let folder = usize::try_from(row.index())
                    .ok()
                    .and_then(|index| targets.get(index));
                if let Some(folder) = folder {
                    this.move_chosen(MoveTarget::Folder(folder.id));
                }
            }
        ));
        popover
    }

    fn active_account(&self) -> Option<Account> {
        let accounts = self.accounts.borrow();
        let id = self.current_folder().map(|f| f.account_id);
        accounts
            .iter()
            .find(|a| Some(a.id) == id)
            .or(accounts.first())
            .cloned()
    }

    fn compose(self: &Rc<Self>, draft: OutgoingMessage, hint: Option<&str>) {
        let Some(account) = self.active_account() else {
            self.add_account();
            return;
        };
        let this = Rc::downgrade(self);
        composer::open(
            &self.app,
            &self.engine,
            &self.accounts.borrow(),
            account.id,
            draft,
            hint,
            move |outcome| {
                if let Some(this) = this.upgrade() {
                    this.toast(match outcome {
                        composer::Outcome::Sent => "Nachricht gesendet",
                        composer::Outcome::Saved => "Entwurf gespeichert",
                    });
                }
            },
        );
    }

    fn reply(self: &Rc<Self>, detail: &EmailDetail, kind: ReplyKind) {
        let Some(account) = self.active_account() else {
            return;
        };
        let mut draft = composer::reply_draft(detail, &account.email, kind);
        if kind != ReplyKind::Forward || detail.attachments.is_empty() {
            self.compose(draft, None);
            return;
        }
        self.toast("Anhänge werden geladen …");
        let id = detail.summary.id;
        let task = self.engine.run(move |e| e.attachments(id));
        let this = self.clone();
        glib::spawn_future_local(async move {
            let hint = match task.await {
                Ok(attachments) => {
                    draft.attachments = attachments;
                    None
                }
                Err(error) => Some(format!(
                    "Die Anhänge fehlen, sie waren nicht ladbar: {error}"
                )),
            };
            this.compose(draft, hint.as_deref());
        });
    }

    pub fn compose_to(self: &Rc<Self>, mailto: &str) {
        self.compose(composer::parse_mailto(mailto), None);
    }

    fn handle_reader(self: &Rc<Self>, action: ReaderAction) {
        match action {
            ReaderAction::Reply(detail, kind) => self.reply(&detail, kind),
            ReaderAction::Compose(mailto) => self.compose_to(&mailto),
            ReaderAction::OpenLink(uri) => {
                let window = self.window.clone();
                self.perform(
                    async move { files::open_link(Some(window.upcast_ref()), &uri).await },
                );
            }
            ReaderAction::EditDraft(id) => {
                let task = self.engine.run(move |e| e.draft(id));
                let this = self.clone();
                glib::spawn_future_local(async move {
                    if let Some(draft) = this.report(task.await) {
                        this.compose(draft, None);
                    }
                });
            }
            ReaderAction::OpenAttachment(target) => {
                self.toast(&format!("„{}“ wird geöffnet …", target.name));
                let task = self.fetch_attachment(target);
                let window = self.window.clone();
                self.perform(async move { files::open(&window, task.await?).await });
            }
            ReaderAction::SaveAttachment(target) => {
                let this = self.clone();
                self.perform(async move {
                    // Erst fragen: das Laden kann dauern.
                    let file = files::choose_target(&this.window, &target.name).await?;
                    if let Some(file) = file {
                        files::save(&file, this.fetch_attachment(target).await?).await?;
                        this.toast("Anhang gespeichert");
                    }
                    Ok(())
                });
            }
            ReaderAction::SaveAll(id) => {
                let this = self.clone();
                self.perform(async move {
                    if let Some(folder) = files::choose_folder(&this.window).await? {
                        let all = this.engine.run(move |e| e.attachments(id)).await?;
                        files::save_all(&folder, all).await?;
                        this.toast("Anhänge gespeichert");
                    }
                    Ok(())
                });
            }
            ReaderAction::LoadFull {
                message_id,
                automatic,
            } => {
                if automatic && !self.completed.borrow_mut().insert(message_id) {
                    return;
                }
                let task = self.engine.run(move |e| e.load_full(message_id, automatic));
                let this = self.clone();
                glib::spawn_future_local(async move {
                    match task.await {
                        Err(error) if automatic => {
                            tracing::info!(%error, "Nachricht nicht vervollständigt");
                        }
                        result => {
                            this.report(result);
                        }
                    }
                });
            }
            ReaderAction::TrustSender(email) => {
                self.perform(self.engine.run(move |e| e.trust_sender(email)));
            }
        }
    }

    fn fetch_attachment(
        &self,
        target: AttachmentRef,
    ) -> impl Future<Output = Result<crate::models::OutgoingAttachment>> + use<> {
        self.engine
            .run(move |e| e.attachment(target.message_id, target.index, target.name))
    }

    // --- Benachrichtigungen ---

    fn notify(&self, mails: &[NewMail]) {
        if !self.settings.get().notifications || self.window.is_active() {
            return;
        }
        let Some(first) = mails.first() else { return };
        let subject = super::thread_row::subject(&first.subject);
        let (id, notification) = if mails.len() == 1 {
            let notification = gio::Notification::new(&first.from);
            notification.set_body(Some(subject));
            (format!("mail-{}", first.thread.id), notification)
        } else {
            let notification = gio::Notification::new(&format!("{} neue Nachrichten", mails.len()));
            let mut senders: Vec<&str> = Vec::new();
            for mail in mails {
                if !senders.contains(&mail.from.as_str()) {
                    senders.push(&mail.from);
                }
            }
            notification.set_body(Some(&senders.join(", ")));
            (format!("mails-{}", first.thread.folder_id), notification)
        };
        notification.set_icon(&gio::ThemedIcon::new(crate::APP_ID));
        notification.set_category(Some("email.arrived"));
        notification.set_default_action_and_target_value(
            "app.open-thread",
            Some(&(first.thread.folder_id, first.thread.id).to_variant()),
        );
        self.app.send_notification(Some(&id), &notification);
        self.notified.borrow_mut().insert(id);
    }

    /// Öffnet eine Konversation aus einer Benachrichtigung.
    pub fn show_thread(self: &Rc<Self>, folder_id: i64, thread_id: i64) {
        self.present();
        self.wanted.set(Some(thread_id));
        match self.folder_by_id(folder_id) {
            Some(folder) if self.folder.get() != Some(folder_id) => self.select_folder(&folder),
            Some(_) => {
                self.close_thread();
                self.search_bar.set_search_mode(false);
                self.search_entry.set_text("");
                self.load_list();
            }
            // Beim Programmstart folgt das Laden erst noch.
            None => self.folder.set(Some(folder_id)),
        }
    }

    fn reply_latest(self: &Rc<Self>, kind: ReplyKind) {
        if let Some(detail) = self.reader.latest() {
            self.reply(&detail, kind);
        }
    }

    // --- Konten ---

    fn add_account(self: &Rc<Self>) {
        let this = Rc::downgrade(self);
        account_dialog::open(&self.window, &self.engine, None, move || {
            if let Some(this) = this.upgrade() {
                this.reload_accounts();
            }
        });
    }

    fn show_preferences(self: &Rc<Self>) {
        let this = Rc::downgrade(self);
        let settings_target = this.clone();
        preferences::open(
            &self.window,
            &self.engine,
            &self.accounts.borrow(),
            self.settings.get(),
            move |settings| {
                if let Some(this) = settings_target.upgrade() {
                    this.settings.set(settings);
                    this.perform(this.engine.run(move |e| e.save_settings(settings)));
                }
            },
            move || {
                if let Some(this) = this.upgrade() {
                    this.reload_accounts();
                }
            },
        );
    }
}

fn references(threads: &[Thread]) -> Vec<ThreadRef> {
    threads.iter().map(Thread::reference).collect()
}
