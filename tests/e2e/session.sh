#!/bin/sh
# Startet einen Befehl mit eigenem D-Bus, Schlüsselbund und Datenverzeichnis.
export HOME=$1/home XDG_DATA_HOME=$1/home/data SSL_CERT_FILE=$1/pki/ca.pem
mkdir -p $XDG_DATA_HOME; export XDG_RUNTIME_DIR=$(mktemp -d); shift
exec dbus-run-session -- sh -c 'printf test > $XDG_RUNTIME_DIR/pw
gnome-keyring-daemon --foreground --unlock --components=secrets <$XDG_RUNTIME_DIR/pw >/dev/null 2>&1 & K=$!
gdbus wait --session --timeout 10 org.freedesktop.secrets
"$@"; R=$?; kill $K; exit $R' x "$@"
