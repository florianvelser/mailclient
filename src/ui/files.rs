//! Anhänge öffnen, speichern und auswählen.

use std::collections::HashSet;
use std::path::PathBuf;

use adw::gtk;
use gtk::{gio, glib, prelude::*};

use crate::error::{Error, Result};
use crate::models::OutgoingAttachment;

/// Übliche Obergrenze der Anbieter, vor der Base64-Kodierung gerechnet
pub const MAX_ATTACHMENTS: usize = 25_000_000;

fn opened_directory() -> PathBuf {
    glib::user_cache_dir().join("mailclient").join("opened")
}

/// Entfernt Kopien, die beim letzten Mal zum Öffnen angelegt wurden.
pub fn clean_up() {
    let _ = std::fs::remove_dir_all(opened_directory());
}

/// Macht aus einem fremden Dateinamen einen harmlosen.
fn safe_name(name: &str) -> String {
    let name: String = name
        .chars()
        .filter(|c| {
            !c.is_control()
                // Schreibrichtungs-Overrides tarnen Endungen („gpj.exe“).
                && !matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
        })
        .map(|c| if matches!(c, '/' | '\\') { '_' } else { c })
        .collect();
    let name = name.trim().trim_start_matches('.');
    // Dateisysteme erlauben 255 Bytes; die Endung soll erhalten bleiben.
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if extension.len() <= 16 => (stem, format!(".{extension}")),
        _ => (name, String::new()),
    };
    let mut end = stem.len().min(200);
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    match format!("{}{extension}", &stem[..end]) {
        name if name.is_empty() => "Anhang".into(),
        name => name,
    }
}

fn is_cancelled(error: &glib::Error) -> bool {
    error.matches(gtk::DialogError::Dismissed) || error.matches(gtk::DialogError::Cancelled)
}

fn failed(error: impl std::fmt::Display) -> Error {
    Error::Invalid(error.to_string())
}

async fn write(file: &gio::File, data: Vec<u8>) -> Result<()> {
    file.replace_contents_future(
        data,
        None,
        false,
        gio::FileCreateFlags::PRIVATE | gio::FileCreateFlags::REPLACE_DESTINATION,
    )
    .await
    .map_err(|(_, error)| failed(error))?;
    Ok(())
}

/// Öffnet eine Kopie mit dem zuständigen Programm.
pub async fn open(parent: &impl IsA<gtk::Window>, attachment: OutgoingAttachment) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    // Ein eigener Ordner je Datei: gleiche Namen überschreiben sich nicht.
    let directory = opened_directory().join(uuid::Uuid::new_v4().to_string());
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)?;
    let file = gio::File::for_path(directory.join(safe_name(&attachment.name)));
    write(&file, attachment.data).await?;
    let launched = match gtk::FileLauncher::new(Some(&file))
        .launch_future(Some(parent))
        .await
    {
        Err(error) if !is_cancelled(&error) => launch_directly(&file.uri(), error).await,
        _ => Ok(()),
    };
    launched.map_err(|error| {
        Error::Invalid(format!(
            "„{}“ lässt sich nicht öffnen: {error}",
            attachment.name
        ))
    })
}

/// Öffnet eine Webadresse im Standardbrowser.
pub async fn open_link(parent: Option<&gtk::Window>, uri: &str) -> Result<()> {
    match gtk::UriLauncher::new(uri).launch_future(parent).await {
        Err(error) if !is_cancelled(&error) => launch_directly(uri, error)
            .await
            .map_err(|error| Error::Invalid(format!("Link lässt sich nicht öffnen: {error}"))),
        _ => Ok(()),
    }
}

/// Zweiter Versuch ohne das Desktop-Portal, das nicht überall funktioniert.
async fn launch_directly(
    uri: &str,
    portal_error: glib::Error,
) -> std::result::Result<(), glib::Error> {
    tracing::info!(%portal_error, "Portal öffnet nicht, starte Programm direkt");
    gio::AppInfo::launch_default_for_uri_future(uri, gio::AppLaunchContext::NONE).await
}

/// Fragt nach dem Speicherort; `false`, wenn abgebrochen wurde.
pub async fn choose_target(
    parent: &impl IsA<gtk::Window>,
    name: &str,
) -> Result<Option<gio::File>> {
    let dialog = gtk::FileDialog::builder()
        .title("Anhang speichern")
        .initial_name(safe_name(name))
        .build();
    match dialog.save_future(Some(parent)).await {
        Ok(file) => Ok(Some(file)),
        Err(error) if is_cancelled(&error) => Ok(None),
        Err(error) => Err(failed(error)),
    }
}

pub async fn save(target: &gio::File, attachment: OutgoingAttachment) -> Result<()> {
    write(target, attachment.data).await
}

pub async fn choose_folder(parent: &impl IsA<gtk::Window>) -> Result<Option<gio::File>> {
    let dialog = gtk::FileDialog::builder()
        .title("Alle Anhänge speichern")
        .accept_label("Hier speichern")
        .build();
    match dialog.select_folder_future(Some(parent)).await {
        Ok(folder) => Ok(Some(folder)),
        Err(error) if is_cancelled(&error) => Ok(None),
        Err(error) => Err(failed(error)),
    }
}

/// Speichert alles in einen Ordner, ohne vorhandene Dateien zu überschreiben.
pub async fn save_all(folder: &gio::File, attachments: Vec<OutgoingAttachment>) -> Result<()> {
    let mut used = HashSet::new();
    for attachment in attachments {
        let name = safe_name(&attachment.name);
        let mut candidate = name.clone();
        let mut number = 2;
        while used.contains(&candidate)
            || folder
                .child(&candidate)
                .query_exists(gio::Cancellable::NONE)
        {
            candidate = match name.rsplit_once('.') {
                Some((stem, extension)) if !stem.is_empty() => {
                    format!("{stem} ({number}).{extension}")
                }
                _ => format!("{name} ({number})"),
            };
            number += 1;
        }
        write(&folder.child(&candidate), attachment.data).await?;
        used.insert(candidate);
    }
    Ok(())
}

/// Lässt Dateien zum Anhängen auswählen; `used` Bytes sind schon belegt.
pub async fn choose_attachments(
    parent: &impl IsA<gtk::Window>,
    mut used: usize,
) -> Result<Vec<OutgoingAttachment>> {
    let dialog = gtk::FileDialog::builder()
        .title("Dateien anhängen")
        .accept_label("Anhängen")
        .build();
    let files = match dialog.open_multiple_future(Some(parent)).await {
        Ok(files) => files,
        Err(error) if is_cancelled(&error) => return Ok(Vec::new()),
        Err(error) => return Err(failed(error)),
    };
    let mut attachments = Vec::new();
    for file in files.iter::<gio::File>().flatten() {
        let info = file
            .query_info_future(
                "standard::display-name,standard::content-type,standard::size",
                gio::FileQueryInfoFlags::NONE,
                glib::Priority::DEFAULT,
            )
            .await
            .map_err(failed)?;
        used += usize::try_from(info.size()).unwrap_or(0);
        if used > MAX_ATTACHMENTS {
            return Err(Error::Invalid(format!(
                "Die Anhänge überschreiten zusammen {}",
                super::format::size(MAX_ATTACHMENTS as u64)
            )));
        }
        let (data, _) = file.load_contents_future().await.map_err(failed)?;
        let mime = info
            .content_type()
            .and_then(|kind| gio::content_type_get_mime_type(&kind))
            .map_or_else(|| "application/octet-stream".into(), String::from);
        attachments.push(OutgoingAttachment {
            name: info.display_name().into(),
            mime,
            data: data.to_vec(),
        });
    }
    Ok(attachments)
}

#[cfg(test)]
mod tests {
    use super::safe_name;

    #[test]
    fn hostile_file_names() {
        assert_eq!(safe_name("../../.bashrc"), "_.._.bashrc");
        assert_eq!(safe_name("a\0b\u{202E}gpj.exe"), "abgpj.exe");
        assert_eq!(safe_name("  "), "Anhang");
        assert_eq!(safe_name("..."), "Anhang");
        let long = safe_name(&format!("{}.pdf", "ü".repeat(300)));
        assert!(long.len() <= 255 && long.ends_with(".pdf"));
    }
}
