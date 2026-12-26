#!/bin/sh
# End-to-End-Test: Dovecot im Container, kleiner SMTP-Server, eigener D-Bus und
# eigener Schlüsselbund. Benötigt docker, openssl, python3 und gnome-keyring.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
cd "$here/../.."
bin=$(cargo test --no-run 2>&1 | sed -n 's/.*Executable.*(\(.*\))/\1/p')
[ -n "$bin" ] || { cargo test --no-run; exit 1; }
work=$(mktemp -d)
smtp=
cleanup() {
    docker rm -f mailclient-e2e >/dev/null 2>&1 || true
    [ -z "$smtp" ] || kill "$smtp" 2>/dev/null || true
    rm -rf "$work"
}
trap cleanup EXIT

mkdir "$work/pki"
(
    cd "$work/pki"
    openssl req -x509 -newkey rsa:2048 -nodes -keyout ca.key -out ca.pem -days 7 -subj "/CN=Test CA"
    openssl req -newkey rsa:2048 -nodes -keyout srv.key -out srv.csr -subj "/CN=localhost"
    printf 'subjectAltName=DNS:localhost\nbasicConstraints=CA:FALSE\n' >ext
    openssl x509 -req -in srv.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 7 -extfile ext -out srv.pem
    chmod 644 srv.key
) 2>/dev/null

docker run -d --rm --name mailclient-e2e -p 127.0.0.1:1993:993 \
    -v "$here/dovecot.conf:/c.conf:ro" -v "$work/pki:/pki:ro" alpine:3.22 sh -c \
    'apk add dovecot >/dev/null; adduser -D -u 1000 m; mkdir /tmp/mail; chown m /tmp/mail; exec dovecot -F -c /c.conf' >/dev/null
python3 -I "$here/smtpd.py" "$work" &
smtp=$!
tries=0
until python3 -I "$here/seed.py" "$work" eva 2>/dev/null; do
    tries=$((tries + 1))
    [ $tries -lt 30 ] || { docker logs mailclient-e2e; exit 1; }
    sleep 1
done
sh "$here/session.sh" "$work" "$PWD/$bin" --ignored
