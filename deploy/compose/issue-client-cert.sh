#!/bin/sh
# Issue a TLS client certificate for a machine, signed by the CA from
# make-certs.sh.
#
#   ./issue-client-cert.sh <name>
#
# Writes certs/clients/<name>.pem and certs/clients/<name>.key (subject
# CN=<name>, valid one year). Give both files to the machine, then register
# it with:  ./add-machine.sh <name> --mtls
set -eu
cd "$(dirname "$0")"
umask 077

[ $# -eq 1 ] || {
  sed -n '2,9p' "$0" | sed 's/^# \{0,1\}//' >&2
  exit 64
}
name=$1
case "$name" in
  "" | *[!A-Za-z0-9._-]*)
    echo "issue-client-cert: name may only contain letters, digits, '.', '_' and '-'" >&2
    exit 64
    ;;
esac
[ -f certs/ca.key ] || {
  echo "issue-client-cert: no CA yet; run ./make-certs.sh first" >&2
  exit 1
}
out=certs/clients/$name
[ ! -e "$out.pem" ] || {
  echo "issue-client-cert: $out.pem already exists; remove it to issue a new one" >&2
  exit 1
}

mkdir -p certs/clients
ext=$(mktemp)
trap 'rm -f "$ext" "$out.csr"' EXIT
printf 'extendedKeyUsage=clientAuth\n' >"$ext"
openssl ecparam -name prime256v1 -genkey -noout -out "$out.key"
openssl req -new -key "$out.key" -subj "/CN=$name" -out "$out.csr"
openssl x509 -req -in "$out.csr" -CA certs/ca.pem -CAkey certs/ca.key \
  -CAcreateserial -days 365 -extfile "$ext" -out "$out.pem" 2>/dev/null
echo "issued $out.pem and $out.key"
