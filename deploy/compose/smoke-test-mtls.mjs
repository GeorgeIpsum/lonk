#!/usr/bin/env node
// End-to-end check of the mTLS overlay (compose.yml + compose.mtls.yml):
// issues a client certificate, registers a machine for it, gets a
// certificate-bound token from Keycloak through Caddy, and uses it on lonkd.
//
//   node smoke-test-mtls.mjs
//
// Needs Node 20+ and the certs/ directory from make-certs.sh. Reads
// KEYCLOAK_URL and LONK_PUBLIC_URL (same defaults as compose.mtls.yml).
import { execFileSync } from 'node:child_process';
import { createHash, randomUUID, X509Certificate } from 'node:crypto';
import { readFileSync, rmSync } from 'node:fs';
import https from 'node:https';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const KEYCLOAK = (process.env.KEYCLOAK_URL ?? 'https://localhost:8443').replace(/\/+$/, '');
const LONK = (process.env.LONK_PUBLIC_URL ?? 'https://localhost:8444').replace(/\/+$/, '');
const TOKEN_URL = `${KEYCLOAK}/realms/lonk/protocol/openid-connect/token`;
const ca = readFileSync(join(HERE, 'certs/ca.pem'));
let passed = 0;

function check(what, ok, detail = '') {
  if (!ok) {
    console.error(`FAIL  ${what}${detail ? `: ${detail}` : ''}`);
    process.exitCode = 1;
    throw new Error('smoke test failed');
  }
  passed += 1;
  console.log(`ok    ${what}`);
}

/** One HTTPS request, optionally presenting a client certificate. */
function request(method, url, { identity, headers = {}, body } = {}) {
  return new Promise((resolve, reject) => {
    const req = https.request(url, { method, headers, ca, cert: identity?.cert, key: identity?.key, agent: false }, (res) => {
      let text = '';
      res.on('data', (chunk) => (text += chunk));
      res.on('end', () => {
        let json;
        try { json = JSON.parse(text); } catch { json = undefined; }
        resolve({ status: res.statusCode, headers: res.headers, json, text });
      });
    });
    req.on('error', reject);
    if (body) req.write(body);
    req.end();
  });
}

function script(name, ...args) {
  return execFileSync(join(HERE, name), args, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });
}

function issue(name) {
  script('issue-client-cert.sh', name);
  const base = join(HERE, 'certs/clients', name);
  const cert = readFileSync(`${base}.pem`);
  return {
    name, cert, key: readFileSync(`${base}.key`), files: [`${base}.pem`, `${base}.key`],
    der: new X509Certificate(cert).raw,
  };
}

const getToken = (clientId, identity) => request('POST', TOKEN_URL, {
  identity,
  headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
  body: new URLSearchParams({ grant_type: 'client_credentials', client_id: clientId }).toString(),
});

const createLink = (token, opts = {}) => request('POST', `${LONK}/api/links`, {
  ...opts,
  headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json', ...opts.headers },
  body: JSON.stringify({ url: 'https://example.com/mtls-smoke' }),
});

const suffix = randomUUID().slice(0, 8);
const issued = [];
const registered = [];

try {
  let res = await request('GET', `${LONK}/.well-known/oauth-protected-resource`);
  check('lonkd is reachable over TLS and advertises certificate-bound tokens',
    res.status === 200 && res.json?.tls_client_certificate_bound_access_tokens === true, res.text);

  const machine = issue(`smoke-mtls-${suffix}`);
  issued.push(machine);
  script('add-machine.sh', machine.name, '--mtls');
  registered.push(machine.name);
  check('a machine is registered for its client certificate', true);

  res = await getToken(machine.name, machine);
  check('Keycloak issues a token over mTLS', res.status === 200, res.text);
  const token = res.json.access_token;
  const claims = JSON.parse(Buffer.from(token.split('.')[1], 'base64url'));
  const thumbprint = createHash('sha256').update(machine.der).digest('base64url');
  check('the token is bound to the certificate', claims.cnf?.['x5t#S256'] === thumbprint, JSON.stringify(claims.cnf));
  check('the token is addressed to lonk-api with the lonk-user role',
    [claims.aud].flat().includes('lonk-api') && claims.roles?.includes('lonk-user'));

  res = await getToken(machine.name);
  check('no token without the certificate', res.status >= 400, `status ${res.status}`);

  res = await createLink(token, { identity: machine });
  check('the machine can create a link with its certificate', res.status === 201, res.text);
  const link = res.json;

  res = await request('GET', `${LONK}/api/links`, { identity: machine, headers: { Authorization: `Bearer ${token}` } });
  check('the link is listed under the machine',
    res.status === 200 && res.json.length === 1 && res.json[0].owner_client === machine.name, res.text);

  // --- the token away from its certificate ---------------------------------
  res = await createLink(token);
  check('the token is refused without a client certificate', res.status === 401, `status ${res.status}`);

  const other = issue(`smoke-mtls-other-${suffix}`);
  issued.push(other);
  res = await createLink(token, { identity: other });
  check('the token is refused with another valid certificate', res.status === 401, `status ${res.status}`);

  res = await createLink(token, { headers: { 'X-Client-Cert': machine.der.toString('base64') } });
  check('a forged certificate header is ignored', res.status === 401, `status ${res.status}`);

  res = await getToken(machine.name, other);
  check('another certificate cannot get the machine\'s token', res.status >= 400, `status ${res.status}`);

  // --- cleanup and revocation ----------------------------------------------
  res = await request('DELETE', `${LONK}/api/links/${link.id}`, { identity: machine, headers: { Authorization: `Bearer ${token}` } });
  check('the machine can delete its link', res.status === 204, `status ${res.status}`);

  script('rm-machine.sh', machine.name);
  res = await getToken(machine.name, machine);
  check('a disabled machine gets no new token', res.status >= 400, `status ${res.status}`);

  console.log(`\n${passed} checks passed`);
} finally {
  for (const name of registered) {
    try { script('rm-machine.sh', name, '--delete'); } catch { /* best effort */ }
  }
  for (const identity of issued) {
    for (const file of identity.files) rmSync(file, { force: true });
  }
}
