//! Datumsangaben in der Schreibweise der Oberfläche.

use adw::gtk::glib;

fn local(timestamp: i64) -> Option<glib::DateTime> {
    glib::DateTime::from_unix_local(timestamp).ok()
}

fn format(date: &glib::DateTime, pattern: &str) -> String {
    date.format(pattern)
        .map(|text| text.trim().to_owned())
        .unwrap_or_default()
}

/// Kurz für Listen: heute die Uhrzeit, sonst Tag, bei älteren mit Jahr.
pub fn short_date(timestamp: i64) -> String {
    let (Some(date), Ok(now)) = (local(timestamp), glib::DateTime::now_local()) else {
        return String::new();
    };
    if date.ymd() == now.ymd() {
        format(&date, "%H:%M")
    } else if date.year() == now.year() {
        format(&date, "%e. %b")
    } else {
        format(&date, "%d.%m.%Y")
    }
}

pub fn long_date(timestamp: i64) -> String {
    local(timestamp)
        .map(|date| format(&date, "%e. %B %Y, %H:%M"))
        .unwrap_or_default()
}

pub fn size(bytes: u64) -> String {
    glib::format_size(bytes).into()
}
