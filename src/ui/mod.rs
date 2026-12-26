//! GTK4/libadwaita-Oberfläche. Läuft vollständig auf dem Main-Thread und
//! spricht ausschließlich über [`Engine`] mit Netzwerk und Datenbank.

mod account_dialog;
mod composer;
mod files;
mod format;
mod html_view;
mod message_list;
mod preferences;
mod reader;
mod sidebar;
mod thread_row;
mod window;

use std::cell::{Cell, RefCell};
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::rc::Rc;

use adw::{gtk, prelude::*};
use gtk::{gio, glib};

use crate::APP_ID;
use crate::error::Result;
use crate::storage::Storage;
use crate::sync::Engine;
use window::MainWindow;

/// Was vor dem ersten Fenster angefordert wurde (Benachrichtigung, mailto-Link).
#[derive(Default)]
struct Shared {
    window: RefCell<Option<Rc<MainWindow>>>,
    starting: Cell<bool>,
    /// Beim Anmelden gestartet: zunächst ohne Fenster.
    hidden: Cell<bool>,
    compose: RefCell<Vec<String>>,
    thread: Cell<Option<(i64, i64)>>,
}

impl Shared {
    fn deliver(&self) {
        let Some(window) = self.window.borrow().clone() else {
            return;
        };
        for mailto in self.compose.take() {
            window.compose_to(&mailto);
        }
        if let Some((folder_id, thread_id)) = self.thread.take() {
            window.show_thread(folder_id, thread_id);
        }
    }
}

pub fn run(runtime: tokio::runtime::Handle) -> glib::ExitCode {
    let app = adw::Application::builder().application_id(APP_ID).build();
    let shared = Rc::new(Shared::default());
    connect_options(&app, &shared);
    app.connect_startup(glib::clone!(
        #[strong]
        shared,
        move |app| {
            load_css();
            gtk::Window::set_default_icon_name(APP_ID);
            add_app_actions(app, &shared);
        }
    ));
    app.connect_activate(move |app| {
        // Ein zweiter Start holt das vorhandene Fenster nach vorn.
        if let Some(window) = &*shared.window.borrow() {
            window.present();
            return;
        }
        if shared.starting.replace(true) {
            // Während des verdeckten Starts doch noch ausdrücklich geöffnet.
            shared.hidden.set(false);
            return;
        }
        let (app, runtime, shared) = (app.clone(), runtime.clone(), shared.clone());
        let hold = app.hold();
        glib::spawn_future_local(async move {
            match open_storage(&runtime).await {
                Ok(storage) => {
                    let (engine, events) = Engine::new(storage, runtime);
                    let window = MainWindow::new(&app, engine, events);
                    if !shared.hidden.get() {
                        window.present();
                    }
                    shared.window.replace(Some(window));
                    shared.deliver();
                }
                Err(error) => show_startup_error(&app, &error.to_string()),
            }
            drop(hold);
        });
    });
    app.run()
}

/// `--background` und `mailto:`-Adressen; beides landet bei der laufenden Instanz.
fn connect_options(app: &adw::Application, shared: &Rc<Shared>) {
    app.add_main_option(
        "background",
        glib::Char::from(b'b'),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        "Ohne Fenster starten und Mails empfangen",
        None,
    );
    app.add_main_option(
        "", // G_OPTION_REMAINING
        glib::Char::from(0),
        glib::OptionFlags::NONE,
        glib::OptionArg::StringArray,
        "",
        Some("[mailto:ADRESSE]"),
    );
    app.connect_handle_local_options(glib::clone!(
        #[strong]
        shared,
        move |app, options| {
            if let Err(error) = app.register(gio::Cancellable::NONE) {
                tracing::error!(%error, "Anmeldung am Sitzungsbus fehlgeschlagen");
                return ControlFlow::Break(glib::ExitCode::FAILURE);
            }
            if options.contains("background") {
                if app.is_remote() {
                    return ControlFlow::Break(glib::ExitCode::SUCCESS);
                }
                shared.hidden.set(true);
            }
            let addresses = options.lookup::<Vec<String>>("").ok().flatten();
            for address in addresses.unwrap_or_default() {
                app.activate_action("compose", Some(&address.to_variant()));
            }
            ControlFlow::Continue(())
        }
    ));
}

fn add_app_actions(app: &adw::Application, shared: &Rc<Shared>) {
    let compose = gio::SimpleAction::new("compose", Some(glib::VariantTy::STRING));
    compose.connect_activate(glib::clone!(
        #[strong]
        shared,
        #[weak]
        app,
        move |_, address| {
            if let Some(address) = address.and_then(|a| a.get::<String>()) {
                shared.compose.borrow_mut().push(address);
                app.activate();
                shared.deliver();
            }
        }
    ));
    let open = gio::SimpleAction::new("open-thread", Some(&<(i64, i64)>::static_variant_type()));
    open.connect_activate(glib::clone!(
        #[strong]
        shared,
        #[weak]
        app,
        move |_, target| {
            shared.thread.set(target.and_then(|t| t.get()));
            app.activate();
            shared.deliver();
        }
    ));
    let quit = gio::SimpleAction::new("quit", None);
    quit.connect_activate(glib::clone!(
        #[strong]
        shared,
        #[weak]
        app,
        move |_, _| {
            let main = shared.window.borrow().as_ref().map(|w| w.window.clone());
            let is_main = |window: &gtk::Window| {
                main.as_ref()
                    .is_some_and(|main| main.upcast_ref::<gtk::Window>() == window)
            };
            // Angefangene Nachrichten fragen vor dem Schließen nach.
            for window in app.windows().iter().filter(|w| !is_main(w)) {
                window.close();
            }
            if app.windows().iter().all(is_main) {
                app.quit();
            }
        }
    ));
    for action in [compose, open, quit] {
        app.add_action(&action);
    }

    for (action, keys) in [
        ("app.quit", &["<Control>q"][..]),
        ("win.compose", &["<Control>n"]),
        ("win.reply", &["<Control>r"]),
        ("win.reply-all", &["<Control><Shift>r"]),
        ("win.forward", &["<Control>l"]),
        ("win.archive", &["<Control>k"]),
        ("win.toggle-read", &["<Control>u"]),
        ("win.toggle-star", &["<Control>d"]),
        ("win.search", &["<Control>f"]),
        ("win.sync", &["F5"]),
        ("win.preferences", &["<Control>comma"]),
        ("window.close", &["<Control>w"]),
    ] {
        app.set_accels_for_action(action, keys);
    }
}

async fn open_storage(runtime: &tokio::runtime::Handle) -> Result<Storage> {
    let dir: PathBuf = glib::user_data_dir().join("mailclient");
    runtime
        .spawn_blocking(move || {
            use std::os::unix::fs::DirBuilderExt;
            // Mails gehen andere Benutzer des Rechners nichts an.
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&dir)?;
            files::clean_up();
            Storage::open(&dir.join("mail.db"))
        })
        .await?
}

fn show_startup_error(app: &adw::Application, message: &str) {
    let page = adw::StatusPage::builder()
        .icon_name("dialog-error-symbolic")
        .title("Start nicht möglich")
        .description(glib::markup_escape_text(message))
        .build();
    let view = adw::ToolbarView::builder().content(&page).build();
    view.add_top_bar(&adw::HeaderBar::new());
    adw::ApplicationWindow::builder()
        .application(app)
        .title("Mailclient")
        .default_width(500)
        .default_height(400)
        .content(&view)
        .build()
        .present();
}

fn load_css() {
    let provider = gtk::CssProvider::new();
    provider.load_from_string(include_str!("style.css"));
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

fn icon_button(icon: &str, tooltip: &str, action: &str) -> gtk::Button {
    gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .action_name(action)
        .build()
}

fn add_action(
    window: &adw::ApplicationWindow,
    name: &str,
    callback: impl Fn() + 'static,
) -> gio::SimpleAction {
    let action = gio::SimpleAction::new(name, None);
    action.connect_activate(move |_, _| callback());
    window.add_action(&action);
    action
}
