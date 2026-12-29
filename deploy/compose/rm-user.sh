#!/bin/sh
# Cut off a person's account created with add-user.sh.
#
#   ./rm-user.sh <username> [--delete]
#
# Disables the account and ends its sessions: Keycloak issues it no more
# tokens, in the browser or for `lonk login`, and tokens it already holds
# stop working when they expire (five minutes at most). Its links keep
# redirecting. --delete removes the account instead of disabling it.
set -eu
cd "$(dirname "$0")"

usage() {
  sed -n '2,9p' "$0" | sed 's/^# \{0,1\}//' >&2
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
esac

# One admin session per run, so two of these scripts can run at once, and
# nothing of it is left behind in the container.
kcconfig=/tmp/lonk-kcadm.$$.config
trap 'docker compose exec -T keycloak rm -f "$kcconfig" >/dev/null 2>&1 || true' EXIT
kc() {
  docker compose exec -T keycloak /opt/keycloak/bin/kcadm.sh "$@" --config "$kcconfig"
}

if ! out=$(docker compose exec -T keycloak sh -c '/opt/keycloak/bin/kcadm.sh config credentials \
  --config "$1" --server http://localhost:8080 --realm master \
  --user "$KC_BOOTSTRAP_ADMIN_USERNAME" --password "$KC_BOOTSTRAP_ADMIN_PASSWORD"' sh "$kcconfig" 2>&1); then
  echo "$out" >&2
  echo "rm-user: could not log in to Keycloak as the bootstrap admin" >&2
  exit 1
fi

id=$(kc get users -r lonk -q "username=$name" -q exact=true --fields id --format csv --noquotes | tr -d '\r')
[ -n "$id" ] || {
  echo "rm-user: no user named '$name'" >&2
  exit 1
}

if [ "$delete" = yes ]; then
  kc delete "users/$id" -r lonk
  echo "deleted user '$name'"
else
  kc update "users/$id" -r lonk -s enabled=false
  kc create "users/$id/logout" -r lonk
  echo "disabled user '$name'"
fi
