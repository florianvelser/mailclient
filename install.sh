#!/bin/sh
# Baut den Mailclient und installiert ihn für den aktuellen Benutzer.
set -eu

app=org.example.Mailclient
prefix=$HOME/.local
autostart=no
uninstall=no

usage() {
    cat <<EOF
Aufruf: ./install.sh [Optionen]

  --prefix PFAD   Zielverzeichnis (Standard: ~/.local)
  --autostart     beim Anmelden ohne Fenster starten und Mails empfangen
  --uninstall     Programm entfernen; Mails und Passwörter bleiben erhalten
  --help          diese Hilfe
EOF
}

die() {
    echo "Fehler: $*" >&2
    exit 1
}

while [ $# -gt 0 ]; do
    case $1 in
        --prefix)
            [ $# -ge 2 ] || die "--prefix braucht einen Pfad"
            prefix=$2
            shift
            ;;
        --prefix=*) prefix=${1#--prefix=} ;;
        --autostart) autostart=yes ;;
        --uninstall) uninstall=yes ;;
        --help | -h)
            usage
            exit 0
            ;;
        *)
            usage >&2
            die "unbekannte Option $1"
            ;;
    esac
    shift
done
case $prefix in
    /*) ;;
    *) die "--prefix muss ein absoluter Pfad sein" ;;
esac
case $prefix in
    # In .desktop-Dateien und sed haben diese Zeichen eine Sonderbedeutung.
    *[\ \"\'\\\`\$\%\|\&]*) die "Leer- und Sonderzeichen im Pfad werden nicht unterstützt" ;;
esac

cd "$(dirname "$0")"
bindir=$prefix/bin
share=$prefix/share
autostart_file=${XDG_CONFIG_HOME:-$HOME/.config}/autostart/$app.desktop

refresh_caches() {
    if command -v update-desktop-database >/dev/null; then
        update-desktop-database -q "$share/applications" || true
    fi
    if command -v gtk4-update-icon-cache >/dev/null && [ -f "$share/icons/hicolor/index.theme" ]; then
        gtk4-update-icon-cache -q "$share/icons/hicolor" || true
    fi
}

if [ "$uninstall" = yes ]; then
    rm -f "$bindir/mailclient" \
        "$share/applications/$app.desktop" \
        "$share/icons/hicolor/scalable/apps/$app.svg" \
        "$share/icons/hicolor/symbolic/apps/$app-symbolic.svg" \
        "$share/metainfo/$app.metainfo.xml"
    # Nur entfernen, wenn der Autostart zu dieser Installation gehört.
    if grep -qsF "Exec=$bindir/mailclient " "$autostart_file"; then
        rm -f "$autostart_file"
    fi
    refresh_caches
    echo "Mailclient wurde entfernt."
    echo "Lokale Mails liegen weiter in ${XDG_DATA_HOME:-$HOME/.local/share}/mailclient."
    exit 0
fi

command -v cargo >/dev/null || die "Rust fehlt. Installation: https://rustup.rs"
command -v cc >/dev/null || die "Ein C-Compiler fehlt (Paket gcc oder clang)."
command -v pkg-config >/dev/null || die "pkg-config fehlt."
missing=
for library in "gtk4 >= 4.18" "libadwaita-1 >= 1.6" "webkitgtk-6.0 >= 2.50"; do
    pkg-config --exists "$library" || missing="$missing
  $library"
done
if [ -n "$missing" ]; then
    cat >&2 <<EOF
Es fehlen Bibliotheken oder sie sind zu alt:$missing

  Arch:           sudo pacman -S --needed gtk4 libadwaita webkitgtk-6.0
  Fedora:         sudo dnf install gtk4-devel libadwaita-devel webkitgtk6.0-devel
  Debian/Ubuntu:  sudo apt install libgtk-4-dev libadwaita-1-dev libwebkitgtk-6.0-dev
EOF
    exit 1
fi

echo "Baue Mailclient (beim ersten Mal einige Minuten) …"
cargo build --release --locked
target=$(cargo metadata --format-version 1 --no-deps --locked |
    sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
[ -x "$target/release/mailclient" ] || die "Das gebaute Programm fehlt unter $target/release"

install -Dm755 "$target/release/mailclient" "$bindir/mailclient"
install -Dm644 "data/$app.svg" "$share/icons/hicolor/scalable/apps/$app.svg"
install -Dm644 "data/$app-symbolic.svg" "$share/icons/hicolor/symbolic/apps/$app-symbolic.svg"
install -Dm644 "data/$app.metainfo.xml" "$share/metainfo/$app.metainfo.xml"
mkdir -p "$share/applications"
sed "s|@BINDIR@|$bindir|g" "data/$app.desktop" >"$share/applications/$app.desktop"

if [ "$autostart" = yes ]; then
    mkdir -p "$(dirname "$autostart_file")"
    cat >"$autostart_file" <<EOF
[Desktop Entry]
Type=Application
Name=Mailclient
Exec=$bindir/mailclient --background
Icon=$app
X-GNOME-UsesNotifications=true
EOF
fi
refresh_caches

echo
echo "Fertig: $bindir/mailclient"
echo "Mailclient steht jetzt in der Anwendungsübersicht."
if [ "$autostart" = yes ]; then
    echo "Er startet künftig beim Anmelden im Hintergrund. Damit er nach dem Schließen des"
    echo "Fensters weiterläuft: Einstellungen → „Im Hintergrund weiterlaufen“."
fi
