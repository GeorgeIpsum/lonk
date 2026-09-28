#!/bin/sh
# Create a private CA and a server certificate for the mTLS overlay.
#
#   ./make-certs.sh [extra-dns-name ...]
#
# Writes certs/ca.pem, certs/ca.key, certs/server.pem and certs/server.key.
# The server certificate covers localhost, 127.0.0.1 and any names given.
# The CA also signs client certificates (issue-client-cert.sh), so whoever
# holds certs/ca.key can mint a certificate for any machine: keep it private.
# Existing files are kept; delete certs/ to start over.
set -eu
cd "$(dirname "$0")"
umask 077
mkdir -p certs/clients

if [ ! -f certs/ca.key ]; then
  openssl ecparam -name prime256v1 -genkey -noout -out certs/ca.key
  openssl req -x509 -new -key certs/ca.key -days 825 -subj "/CN=lonk dev CA" \
    -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" \
    -out certs/ca.pem
  echo "created CA: certs/ca.pem"
else
  echo "keeping existing CA: certs/ca.pem"
fi

if [ ! -f certs/server.key ]; then
  san="DNS:localhost,IP:127.0.0.1"
  for name in "$@"; do
    case "$name" in
      "" | *[!A-Za-z0-9.-]*)
        echo "make-certs: not a DNS name: $name" >&2
        exit 64
        ;;
    esac
    san="$san,DNS:$name"
  done
  ext=$(mktemp)
  trap 'rm -f "$ext" certs/server.csr' EXIT
  printf 'subjectAltName=%s\nextendedKeyUsage=serverAuth\n' "$san" >"$ext"
  openssl ecparam -name prime256v1 -genkey -noout -out certs/server.key
  openssl req -new -key certs/server.key -subj "/CN=localhost" -out certs/server.csr
  openssl x509 -req -in certs/server.csr -CA certs/ca.pem -CAkey certs/ca.key \
    -CAcreateserial -days 825 -extfile "$ext" -out certs/server.pem 2>/dev/null
  echo "created server certificate: certs/server.pem ($san)"
else
  echo "keeping existing server certificate: certs/server.pem"
fi

# Public halves may be read by anyone; the keys stay owner-only.
chmod 644 certs/ca.pem certs/server.pem
