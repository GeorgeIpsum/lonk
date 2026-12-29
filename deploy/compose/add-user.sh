#!/bin/sh
# Create a person's account in the compose stack's Keycloak.
#
#   ./add-user.sh <username> [--admin | --reader]
#
# Prints a temporary password on stdout. The person signs in with it once
# (in the web UI, or with `lonk login`) and Keycloak makes them choose their
# own and fill in their profile.
#
# --admin grants lonk-admin (manage every link) instead of lonk-user.
# --reader grants lonk-reader instead: the person can look links up by slug
# and do nothing else.
set -eu
cd "$(dirname "$0")"

usage() {
  sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//' >&2
  exit 64
}

[ $# -ge 1 ] || usage
name=$1
role=lonk-user
case "${2:-}" in
  "") ;;
  --admin) role=lonk-admin ;;
  --reader) role=lonk-reader ;;
  *) usage ;;
esac
case "$name" in
  "" | *[!A-Za-z0-9._-]*)
    echo "add-user: username may only contain letters, digits, '.', '_' and '-'" >&2
    exit 64
    ;;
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
  echo "add-user: could not log in to Keycloak as the bootstrap admin" >&2
  exit 1
fi

password=$(od -An -N12 -tx1 /dev/urandom | tr -d ' \n')

kc create users -r lonk -s "username=$name" -s enabled=true >&2
# The password goes in on stdin, not on a command line other users can see.
printf '%s\n' "$password" | docker compose exec -T keycloak sh -c '
  read -r password
  /opt/keycloak/bin/kcadm.sh set-password -r lonk --username "$1" \
    --new-password "$password" --temporary --config "$2"' sh "$name" "$kcconfig" >&2
# A realm imported before the reader role existed does not have it yet.
if [ "$role" = lonk-reader ] && ! kc get roles/lonk-reader -r lonk >/dev/null 2>&1; then
  kc create roles -r lonk -s name=lonk-reader \
    -s 'description=May look up any live link by slug, metadata included, and nothing else.' >&2
fi
kc add-roles -r lonk --uusername "$name" --rolename "$role" >&2

echo "created user '$name' with role $role; temporary password:" >&2
printf '%s\n' "$password"
