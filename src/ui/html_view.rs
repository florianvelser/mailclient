//! Isolierte Darstellung einer HTML-Mail mit WebKit.
//!
//! Fremdes HTML darf hier nur gestalten: Skripte sind abgeschaltet, externe
//! Bilder gibt es erst auf Wunsch, Links öffnet der Standardbrowser. Jede Ansicht
//! läuft in WebKits eigenem, abgeschottetem Prozess und ist so hoch wie ihr
//! Inhalt, damit die ganze Konversation gemeinsam scrollt.

use std::cell::Cell;
use std::rc::Rc;

use adw::gtk;
use gtk::{gdk, gio, glib};
use webkit6::prelude::*;
use webkit6::{
    HardwareAccelerationPolicy, NavigationPolicyDecision, NavigationType, NetworkProxyMode,
    NetworkProxySettings, NetworkSession, PolicyDecisionType, Settings, UserContentInjectedFrames,
    UserContentManager, UserScript, UserScriptInjectionTime, UserStyleLevel, UserStyleSheet,
    WebContext, WebView,
};

use crate::models::EmailDetail;
use crate::render;
use crate::sync::Engine;

/// Eigene Skriptumgebung, an die Inhalte der Mail nicht herankommen.
const WORLD: &str = "mailclient";
const CHANNEL: &str = "size";
/// Darüber hinaus kann GTK Inhalte nicht mehr zuverlässig zeichnen.
const MAX_HEIGHT: i32 = 30_000;
const MIN_ZOOM: f64 = 0.3;

/// Meldet Höhe, benötigte und verfügbare Breite, sobald sich das Layout ändert.
/// Höhen, die sich auf das Fenster beziehen, ergeben hier keinen Sinn und werden
/// aufgehoben. Wächst der Inhalt trotzdem mit seiner Ansicht mit, endet das nach
/// wenigen Schritten.
const MEASURE: &str = r#"(() => {
  let last = 0, step = 0, repeats = 0;
  for (const el of document.querySelectorAll('[height$="%"]')) el.removeAttribute('height');
  for (const el of document.querySelectorAll('[style*="height"]'))
    for (const name of ['height', 'min-height'])
      if (/(%|vh)$/.test(el.style.getPropertyValue(name)))
        el.style.setProperty(name, 'auto', 'important');
  const measure = () => {
    const body = document.body;
    if (!body) return;
    const range = document.createRange();
    range.selectNodeContents(body);
    const style = getComputedStyle(body);
    const height = Math.ceil(range.getBoundingClientRect().bottom + window.scrollY
      + parseFloat(style.paddingBottom) + parseFloat(style.marginBottom));
    const delta = height - last;
    if (delta === 0) return send(height);
    repeats = delta > 0 && delta === step ? repeats + 1 : 0;
    if (repeats > 3) return;
    step = delta;
    last = height;
    send(height);
  };
  const send = height => window.webkit.messageHandlers.size.postMessage(
    [height, document.documentElement.scrollWidth, window.innerWidth].join(' '));
  new ResizeObserver(measure).observe(document.documentElement);
  if (document.body) new ResizeObserver(measure).observe(document.body);
  document.addEventListener('load', measure, true);
  window.addEventListener('load', measure);
  window.addEventListener('resize', measure);
  measure();
})();"#;

const STYLE: &str = "html, body { height: auto !important; min-height: 0 !important; }
body { margin: 0; padding: 1px 0; font-family: system-ui, sans-serif; font-size: 15px;
  line-height: 1.4; overflow-wrap: break-word; }
blockquote { margin: 0 0 0 4px; padding-left: 10px; border-left: 2px solid #9a9996; }
pre { white-space: pre-wrap; }
iframe, object, embed { display: none; }
::-webkit-scrollbar { display: none; }";
const LIGHT: &str = "html { background: #ffffff; color: #1e1e1e; }";
const DARK: &str = "html { color-scheme: dark; color: #ffffff; } a { color: #78aeed; }";

/// Gemeinsame WebKit-Umgebung aller Nachrichten.
pub struct HtmlRenderer {
    context: WebContext,
    /// Zweite Absicherung neben der Inhaltsrichtlinie: ein toter Proxy, über den
    /// keine Anfrage das Haus verlässt.
    offline: NetworkSession,
    online: NetworkSession,
    settings: Settings,
}

impl HtmlRenderer {
    pub fn new(engine: &Engine) -> Self {
        let context = WebContext::new();
        let engine = engine.clone();
        context.register_uri_scheme("cid", move |request| {
            serve_embedded(&engine, request.clone());
        });

        let offline = NetworkSession::new_ephemeral();
        let nowhere = NetworkProxySettings::new(Some("http://127.0.0.1:1"), &[]);
        offline.set_proxy_settings(NetworkProxyMode::Custom, Some(&nowhere));
        let online = NetworkSession::new_ephemeral();

        let settings = Settings::builder()
            // Nur für das eigene Messskript; Skripte der Mail laufen nicht.
            .enable_javascript(true)
            .enable_javascript_markup(false)
            .javascript_can_open_windows_automatically(false)
            .allow_modal_dialogs(false)
            .enable_html5_database(false)
            .enable_html5_local_storage(false)
            .enable_media(false)
            .enable_webgl(false)
            .enable_webaudio(false)
            .enable_page_cache(false)
            .enable_developer_extras(false)
            .enable_back_forward_navigation_gestures(false)
            .hardware_acceleration_policy(HardwareAccelerationPolicy::Never)
            .build();
        Self {
            context,
            offline,
            online,
            settings,
        }
    }

    /// Baut die Ansicht. `on_link` erhält angeklickte Adressen, `on_scroll`
    /// Tasten zum Blättern, die sonst in der Ansicht hängen blieben.
    pub fn view(
        &self,
        detail: &EmailDetail,
        html: &str,
        remote: bool,
        on_link: Rc<dyn Fn(&str)>,
        on_scroll: Rc<dyn Fn(gtk::ScrollType)>,
    ) -> gtk::Widget {
        let own_colors = render::has_own_colors(html);
        let dark = adw::StyleManager::default().is_dark() && !own_colors;
        let manager = UserContentManager::new();
        manager.add_style_sheet(&UserStyleSheet::new(
            &format!("{STYLE}\n{}", if dark { DARK } else { LIGHT }),
            UserContentInjectedFrames::AllFrames,
            UserStyleLevel::User,
            &[],
            &[],
        ));
        manager.add_script(&UserScript::for_world(
            MEASURE,
            UserContentInjectedFrames::TopFrame,
            UserScriptInjectionTime::End,
            WORLD,
            &[],
            &[],
        ));
        manager.register_script_message_handler(CHANNEL, Some(WORLD));

        let images = if remote {
            "data: cid: https: http:"
        } else {
            "data: cid:"
        };
        let view = WebView::builder()
            .web_context(&self.context)
            .network_session(if remote { &self.online } else { &self.offline })
            .settings(&self.settings)
            .user_content_manager(&manager)
            .default_content_security_policy(format!(
                "default-src 'none'; img-src {images}; style-src 'unsafe-inline'; \
                 font-src data:; form-action 'none'; base-uri 'none'"
            ))
            .height_request(60)
            .hexpand(true)
            .css_classes(["html-view"])
            .build();
        view.set_overflow(gtk::Overflow::Hidden);
        view.set_background_color(&if dark {
            gdk::RGBA::TRANSPARENT
        } else {
            gdk::RGBA::WHITE
        });

        fit_to_content(&manager, &view);
        open_links_outside(&view, on_link);
        restrict_menu(&view);
        forward_keys(&view, on_scroll);
        view.connect_permission_request(|_, request| {
            request.deny();
            true
        });

        // Stürzt WebKit an einer Mail ab, bleibt wenigstens ihr Text lesbar.
        let fallback = gtk::Label::builder()
            .use_markup(true)
            .wrap(true)
            .xalign(0.0)
            .selectable(true)
            .visible(false)
            .build();
        let text = detail.text.clone();
        view.connect_web_process_terminated(glib::clone!(
            #[weak]
            fallback,
            move |view, reason| {
                tracing::warn!(?reason, "Webansicht beendet");
                fallback.set_markup(&render::text_to_markup(&text));
                fallback.set_visible(true);
                view.set_visible(false);
            }
        ));

        let html = render::address_embedded(html, detail.summary.id);
        view.load_html(&html, None);
        let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
        container.append(&view);
        container.append(&fallback);
        container.upcast()
    }
}

/// Passt die Höhe dem Inhalt an und verkleinert zu breite Mails.
fn fit_to_content(manager: &UserContentManager, view: &WebView) {
    let width = Cell::new(0);
    manager.connect_script_message_received(
        Some(CHANNEL),
        glib::clone!(
            #[weak]
            view,
            move |_, message| {
                let message = message.to_str();
                let mut numbers = message.split(' ').map(|n| n.parse::<f64>().ok());
                let (Some(Some(height)), Some(Some(needed)), Some(Some(available))) =
                    (numbers.next(), numbers.next(), numbers.next())
                else {
                    return;
                };
                let zoom = view.zoom_level();
                if width.replace(view.width()) != view.width() && zoom < 1.0 {
                    // Neue Fensterbreite: erneut in Originalgröße versuchen.
                    view.set_zoom_level(1.0);
                    return;
                }
                // Meldungen von vor der letzten Größenänderung sind überholt.
                if (available * zoom - f64::from(view.width())).abs() > 4.0 {
                    return;
                }
                if needed > available + 2.0 && available > 0.0 && zoom > MIN_ZOOM {
                    view.set_zoom_level((zoom * available / needed).max(MIN_ZOOM));
                }
                let height = (height * view.zoom_level()).ceil().max(1.0) as i32;
                view.set_height_request(height.min(MAX_HEIGHT));
            }
        ),
    );
}

fn open_links_outside(view: &WebView, on_link: Rc<dyn Fn(&str)>) {
    view.connect_decide_policy(move |_, decision, kind| {
        if kind == PolicyDecisionType::Response {
            return false;
        }
        let action = decision
            .downcast_ref::<NavigationPolicyDecision>()
            .and_then(NavigationPolicyDecision::navigation_action);
        let Some(action) = action else {
            decision.ignore();
            return true;
        };
        let uri = action.request().and_then(|request| request.uri());
        let uri = uri.as_deref().unwrap_or_default();
        if kind == PolicyDecisionType::NavigationAction && uri.starts_with("about:") {
            return false;
        }
        // Alles andere verlässt die Ansicht, und nur auf ausdrücklichen Klick.
        decision.ignore();
        if action.navigation_type() == NavigationType::LinkClicked && action.is_user_gesture() {
            on_link(uri);
        }
        true
    });
    // Das echte Ziel zeigen, bevor jemand klickt.
    view.connect_mouse_target_changed(|view, target, _| {
        view.set_tooltip_text(target.link_uri().as_deref());
    });
}

/// Nur Kopieren; „Neu laden“ oder „Bild speichern unter“ ergeben hier keinen Sinn.
fn restrict_menu(view: &WebView) {
    use webkit6::ContextMenuAction as Action;
    view.connect_context_menu(|_, menu, _| {
        for item in menu.items() {
            let keep = matches!(
                item.stock_action(),
                Action::Copy
                    | Action::SelectAll
                    | Action::CopyLinkToClipboard
                    | Action::CopyImageToClipboard
            );
            if !keep {
                menu.remove(&item);
            }
        }
        menu.n_items() == 0
    });
}

fn forward_keys(view: &WebView, on_scroll: Rc<dyn Fn(gtk::ScrollType)>) {
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        if !(modifiers & gtk::accelerator_get_default_mod_mask()).is_empty() {
            return glib::Propagation::Proceed;
        }
        let scroll = match key {
            gdk::Key::Up => gtk::ScrollType::StepUp,
            gdk::Key::Down => gtk::ScrollType::StepDown,
            gdk::Key::Page_Up => gtk::ScrollType::PageUp,
            gdk::Key::Page_Down | gdk::Key::space => gtk::ScrollType::PageDown,
            gdk::Key::Home => gtk::ScrollType::Start,
            gdk::Key::End => gtk::ScrollType::End,
            _ => return glib::Propagation::Proceed,
        };
        on_scroll(scroll);
        glib::Propagation::Stop
    });
    view.add_controller(keys);
}

/// Liefert `cid:<Nachricht>/<Content-ID>` aus der Mail selbst.
fn serve_embedded(engine: &Engine, request: webkit6::URISchemeRequest) {
    let uri = request.uri().unwrap_or_default();
    let target = uri
        .strip_prefix("cid:")
        .and_then(|rest| rest.split_once('/'))
        .and_then(|(id, cid)| Some((id.parse::<i64>().ok()?, cid)));
    let Some((message_id, cid)) = target else {
        request.finish_error(&mut glib::Error::new(gio::IOErrorEnum::NotFound, "cid"));
        return;
    };
    let cid = glib::Uri::unescape_string(cid, None).map_or_else(|| cid.to_owned(), Into::into);
    let task = engine.run(move |engine| engine.embedded(message_id, cid));
    glib::spawn_future_local(async move {
        match task.await {
            Ok((mime, data)) => {
                let length = data.len() as i64;
                let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from_owned(data));
                request.finish(&stream, length, Some(&mime));
            }
            Err(error) => {
                tracing::info!(%error, "Eingebettetes Bild nicht geladen");
                request.finish_error(&mut glib::Error::new(
                    gio::IOErrorEnum::NotFound,
                    &error.to_string(),
                ));
            }
        }
    });
}
