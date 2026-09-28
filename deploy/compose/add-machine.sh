#!/bin/sh
# Register a machine client in the compose stack's Keycloak.
#
#   ./add-machine.sh <name> <public-jwk-file> [--admin | --reader [--user]]
#   ./add-machine.sh <name> --mtls [--admin | --reader [--user]]
#
# First form: <public-jwk-file> holds the machine's PUBLIC key as a JWK (or a
# JWKS), e.g. from `lonk keygen`. The machine authenticates by signing with
# the matching private key and gets DPoP-bound access tokens.
#
# Second form (needs the mTLS overlay, compose.mtls.yml): the machine
# authenticates with a TLS client certificate whose subject is CN=<name>,
# e.g. from ./issue-client-cert.sh, and gets tokens bound to that certificate.
#
# --admin grants lonk-admin (manage every link) instead of lonk-user.
# --reader grants lonk-reader instead: the machine can look up any live link
# by slug, metadata included, and do nothing else. Add --user for a machine
# that also creates links of its own.
set -eu
cd "$(dirname "$0")"

usage() {
  sed -n '2,18p' "$0" | sed 's/^# \{0,1\}//' >&2
  exit 64
}

[ $# -ge 2 ] || usage
name=$1
shift
admin=no
reader=no
user=no
mtls=no
jwk_file=
for arg in "$@"; do
  case "$arg" in
    --admin) admin=yes ;;
    --reader) reader=yes ;;
    --user) user=yes ;;
    --mtls) mtls=yes ;;
    -*) usage ;;
    *)
      [ -z "$jwk_file" ] || usage
      jwk_file=$arg
      ;;
  esac
done

case "$admin$reader$user" in
  yesno*) roles=lonk-admin ;;
  noyesno) roles=lonk-reader ;;
  noyesyes) roles="lonk-user lonk-reader" ;;
  nono*) roles=lonk-user ;;
  *) usage ;;
esac

case "$name" in
  "" | *[!A-Za-z0-9._-]*)
    echo "add-machine: name may only contain letters, digits, '.', '_' and '-'" >&2
    exit 64
    ;;
esac

if [ "$mtls" = yes ]; then
  [ -z "$jwk_file" ] || usage
  authenticator=client-x509
  # Exact subject match. Any certificate from the CA Caddy trusts with this
  # subject is this machine, so the CA key is what guards the identity.
  attributes="\"x509.subjectdn\": \"CN=$name\",
    \"x509.allow.regex.pattern.comparison\": \"false\",
    \"tls.client.certificate.bound.access.tokens\": \"true\""
  how="its TLS client certificate (CN=$name)"
else
  [ -n "$jwk_file" ] || usage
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
  authenticator=client-jwt
  attributes="\"use.jwks.string\": \"true\",
    \"jwks.string\": \"$jwks_string\",
    \"dpop.bound.access.tokens\": \"true\""
  how="its key"
fi

# One admin session per run, so two of these scripts can run at once, and
# nothing of it is left behind in the container.
kcconfig=/tmp/lonk-kcadm.$$.config
trap 'docker compose exec -T keycloak rm -f "$kcconfig" >/dev/null 2>&1 || true' EXIT
kc() {
  docker compose exec -T keycloak /opt/keycloak/bin/kcadm.sh "$@" --config "$kcconfig"
}

# Log in with the bootstrap admin, using the credentials already in the container.
if ! out=$(docker compose exec -T keycloak sh -c '/opt/keycloak/bin/kcadm.sh config credentials \
  --config "$1" --server http://localhost:8080 --realm master \
  --user "$KC_BOOTSTRAP_ADMIN_USERNAME" --password "$KC_BOOTSTRAP_ADMIN_PASSWORD"' sh "$kcconfig" 2>&1); then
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
  "clientAuthenticatorType": "$authenticator",
  "attributes": {
    $attributes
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

for role in $roles; do
  # A realm imported before the reader role existed does not have it yet.
  if [ "$role" = lonk-reader ] && ! kc get roles/lonk-reader -r lonk >/dev/null 2>&1; then
    kc create roles -r lonk -s name=lonk-reader \
      -s 'description=May look up any live link by slug, metadata included, and nothing else.' >/dev/null
  fi
  kc add-roles -r lonk --uusername "service-account-$name" --rolename "$role" >/dev/null
done

echo "registered machine client '$name' with role(s) $roles, authenticating with $how"
