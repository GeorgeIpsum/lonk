#!/bin/sh
# Register a machine client in the compose stack's Keycloak.
#
#   ./add-machine.sh <name> <public-jwk-file> [--admin]
#
# <public-jwk-file> holds the machine's PUBLIC key as a JWK (or a JWKS). The
# machine authenticates by signing with the matching private key, which never
# leaves it; Keycloak then issues it DPoP-bound access tokens for lonkd.
# --admin grants lonk-admin (manage every link) instead of lonk-user.
set -eu
cd "$(dirname "$0")"

usage() {
  sed -n '2,9p' "$0" | sed 's/^# \{0,1\}//' >&2
  exit 64
}

[ $# -ge 2 ] || usage
name=$1
jwk_file=$2
role=lonk-user
case "${3:-}" in
  "") ;;
  --admin) role=lonk-admin ;;
  *) usage ;;
esac

case "$name" in
  "" | *[!A-Za-z0-9._-]*)
    echo "add-machine: name may only contain letters, digits, '.', '_' and '-'" >&2
    exit 64
    ;;
esac
[ -r "$jwk_file" ] || {
  echo "add-machine: cannot read $jwk_file" >&2
  exit 66
}
# "d" is the private part of an EC, OKP or RSA key.
if grep -Eq '"d"[[:space:]]*:' "$jwk_file"; then
  echo "add-machine: $jwk_file contains a PRIVATE key; pass the public JWK only" >&2
  exit 65
fi

jwk=$(tr -d '\n\r\t' <"$jwk_file")
case "$jwk" in
  *'"keys"'*) jwks=$jwk ;;
  *) jwks="{\"keys\":[$jwk]}" ;;
esac
# The key set is stored as a string attribute: escape it as a JSON string.
jwks_string=$(printf '%s' "$jwks" | sed 's/\\/\\\\/g; s/"/\\"/g')

kc() {
  docker compose exec -T keycloak /opt/keycloak/bin/kcadm.sh "$@" --config /tmp/lonk-kcadm.config
}

# Log in with the bootstrap admin, using the credentials already in the container.
if ! out=$(docker compose exec -T keycloak sh -c '/opt/keycloak/bin/kcadm.sh config credentials \
  --config /tmp/lonk-kcadm.config --server http://localhost:8080 --realm master \
  --user "$KC_BOOTSTRAP_ADMIN_USERNAME" --password "$KC_BOOTSTRAP_ADMIN_PASSWORD"' 2>&1); then
  echo "$out" >&2
  echo "add-machine: could not log in to Keycloak as the bootstrap admin" >&2
  exit 1
fi

kc create clients -r lonk -f - >/dev/null <<JSON
{
  "clientId": "$name",
  "name": "lonk machine: $name",
  "publicClient": false,
  "serviceAccountsEnabled": true,
  "standardFlowEnabled": false,
  "implicitFlowEnabled": false,
  "directAccessGrantsEnabled": false,
  "clientAuthenticatorType": "client-jwt",
  "attributes": {
    "use.jwks.string": "true",
    "jwks.string": "$jwks_string",
    "dpop.bound.access.tokens": "true"
  },
  "protocolMappers": [
    {
      "name": "lonk-api audience",
      "protocol": "openid-connect",
      "protocolMapper": "oidc-audience-mapper",
      "config": {
        "included.custom.audience": "lonk-api",
        "access.token.claim": "true",
        "id.token.claim": "false"
      }
    },
    {
      "name": "lonk roles",
      "protocol": "openid-connect",
      "protocolMapper": "oidc-usermodel-realm-role-mapper",
      "config": {
        "claim.name": "roles",
        "jsonType.label": "String",
        "multivalued": "true",
        "access.token.claim": "true",
        "id.token.claim": "false",
        "userinfo.token.claim": "false"
      }
    }
  ]
}
JSON

kc add-roles -r lonk --uusername "service-account-$name" --rolename "$role" >/dev/null

echo "registered machine client '$name' with role $role"
