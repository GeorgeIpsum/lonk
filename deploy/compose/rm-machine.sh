#!/bin/sh
# Cut off a machine client registered with add-machine.sh.
#
#   ./rm-machine.sh <name> [--delete]
#
# Disables the client: Keycloak issues it no more tokens, and tokens it
# already holds stop working when they expire (five minutes at most). Its
# links keep redirecting. --delete removes the client instead of disabling it.
set -eu
cd "$(dirname "$0")"

usage() {
  sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//' >&2
  exit 64
}

[ $# -ge 1 ] || usage
name=$1
delete=no
case "${2:-}" in
  "") ;;
  --delete) delete=yes ;;
  *) usage ;;
esac
case "$name" in
  "" | *[!A-Za-z0-9._-]*) usage ;;
  lonk-web | lonk-cli)
    echo "rm-machine: $name is one of lonk's own clients, not a machine" >&2
    exit 64
    ;;
esac

kc() {
  docker compose exec -T keycloak /opt/keycloak/bin/kcadm.sh "$@" --config /tmp/lonk-kcadm.config
}

if ! out=$(docker compose exec -T keycloak sh -c '/opt/keycloak/bin/kcadm.sh config credentials \
  --config /tmp/lonk-kcadm.config --server http://localhost:8080 --realm master \
  --user "$KC_BOOTSTRAP_ADMIN_USERNAME" --password "$KC_BOOTSTRAP_ADMIN_PASSWORD"' 2>&1); then
  echo "$out" >&2
  echo "rm-machine: could not log in to Keycloak as the bootstrap admin" >&2
  exit 1
fi

id=$(kc get clients -r lonk -q "clientId=$name" --fields id --format csv --noquotes | tr -d '\r')
[ -n "$id" ] || {
  echo "rm-machine: no client named '$name'" >&2
  exit 1
}

if [ "$delete" = yes ]; then
  kc delete "clients/$id" -r lonk
  echo "deleted machine client '$name'"
else
  kc update "clients/$id" -r lonk -s enabled=false
  echo "disabled machine client '$name'"
fi
